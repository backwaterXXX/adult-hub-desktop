//! The fetch/refresh pipeline: bounded batch downloads, per-request
//! de-duplication and the catalog/channel refresh entry points.
use super::single::{
    update_catalog_thumbnail_at, update_channel_thumbnail_at, update_thumbnail_state,
};
use super::*;
use crate::{MainWindow, VideoCardData, VideoCardRowData};
use adult_hub_client::TvItem;
use slint::Model;
use std::collections::HashMap;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Condvar, Mutex};

/// Fetches and caches artwork on workers, returning decoded RGBA instead of a
/// Slint image. Slint image handles are not `Send`, so the UI thread only turns
/// the finished pixels into an image (a copy, never a decode).
pub fn fetch_card_thumbnail(
    request: &ThumbnailRequest,
    token: Option<&str>,
) -> Option<FetchedThumbnail> {
    fetch_card_thumbnail_sized(request, token, crate::thumbnails::CARD_ARTWORK_WIDTH)
}

pub fn fetch_card_thumbnail_sized(
    request: &ThumbnailRequest,
    token: Option<&str>,
    max_width: u32,
) -> Option<FetchedThumbnail> {
    fetch_card_thumbnail_outcome_sized(request, token, max_width).thumbnail
}

pub fn fetch_card_thumbnail_outcome(
    request: &ThumbnailRequest,
    token: Option<&str>,
) -> CardFetchOutcome {
    fetch_card_thumbnail_outcome_sized(request, token, crate::thumbnails::CARD_ARTWORK_WIDTH)
}

fn fetch_card_thumbnail_outcome_sized(
    request: &ThumbnailRequest,
    token: Option<&str>,
    max_width: u32,
) -> CardFetchOutcome {
    let no_outcome = || CardFetchOutcome {
        thumbnail: None,
        transient: false,
    };
    let key = thumbnail_flight_key(request, token, max_width);
    let flights = THUMBNAIL_FLIGHTS.get_or_init(|| Mutex::new(HashMap::new()));
    let (flight, is_leader) = {
        let Ok(mut flights) = flights.lock() else {
            return no_outcome();
        };
        if let Some(flight) = flights.get(&key) {
            (flight.clone(), false)
        } else {
            let flight = Arc::new(ThumbnailFlight {
                result: Mutex::new(None),
                completed: Condvar::new(),
            });
            flights.insert(key.clone(), flight.clone());
            (flight, true)
        }
    };

    if !is_leader {
        let Ok(mut result) = flight.result.lock() else {
            return no_outcome();
        };
        while result.is_none() {
            let Ok(waited) = flight.completed.wait(result) else {
                return no_outcome();
            };
            result = waited;
        }
        return result.clone().unwrap_or_else(no_outcome);
    }

    // Network and decode concurrency is capped inside the artwork pipeline.
    // Catch panics at this worker boundary so every in-flight request still
    // resolves to a terminal Failed result and wakes deduplicated waiters.
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        Some(fetch_card_thumbnail_inner(request, token, max_width))
    }))
    .ok()
    .flatten()
    .unwrap_or_else(no_outcome);

    if let Ok(mut stored) = flight.result.lock() {
        *stored = Some(outcome.clone());
        flight.completed.notify_all();
    }
    if let Ok(mut flights) = flights.lock() {
        flights.remove(&key);
    }
    outcome
}

fn fetch_card_thumbnail_inner(
    request: &ThumbnailRequest,
    token: Option<&str>,
    max_width: u32,
) -> CardFetchOutcome {
    // Library artwork always wins: the resolver poster (primary) is tried
    // before the generated phash frame (fallback) even for resuming items.
    // A mid-playback frame may be watch-progress flavour, but it must not
    // replace a correct library image with an arbitrary frame.
    let candidates = [
        request.primary_url.as_str(),
        request.fallback_url.as_str(),
        request.alternate_url.as_str(),
    ];

    let mut last_resort = None;
    let mut transient = false;
    for candidate in candidates {
        let (fetched, candidate_transient) = ensure_thumbnail_detail(candidate, token, max_width);
        if fetched.is_none() {
            transient |= candidate_transient;
        }
        let Some((url, artwork)) = fetched else {
            continue;
        };
        let fetched = FetchedThumbnail { url, artwork };
        if !fetched.artwork.poor {
            return CardFetchOutcome {
                thumbnail: Some(fetched),
                transient: false,
            };
        }
        // Keep a decoded image as a last resort, but let later image types
        // replace blank/near-black placeholders when they are available.
        last_resort.get_or_insert(fetched);
    }
    let transient = last_resort.is_none() && transient;
    if transient {
        let short_id = request.id.chars().take(8).collect::<String>();
        crate::diagnostics::GLOBAL_LOG.w(
            "Thumbnail",
            &format!("record {short_id}: transient artwork failure, background retry scheduled"),
        );
    }
    CardFetchOutcome {
        thumbnail: last_resort,
        transient,
    }
}

pub fn fetch_thumbnail_batch(
    requests: &[ThumbnailRequest],
    token: Option<&str>,
) -> Vec<(usize, FetchedThumbnail)> {
    fetch_thumbnail_batch_outcomes(requests, token)
        .into_iter()
        .filter_map(|(index, outcome)| outcome.thumbnail.map(|thumbnail| (index, thumbnail)))
        .collect()
}

pub fn fetch_thumbnail_batch_outcomes(
    requests: &[ThumbnailRequest],
    token: Option<&str>,
) -> Vec<(usize, CardFetchOutcome)> {
    std::thread::scope(|scope| {
        let jobs = requests
            .iter()
            .enumerate()
            .map(|(index, request)| {
                scope.spawn(move || Some((index, fetch_card_thumbnail_outcome(request, token))))
            })
            .collect::<Vec<_>>();
        jobs.into_iter()
            .filter_map(|job| job.join().ok().flatten())
            .collect()
    })
}

pub(super) fn log_records_without_thumbnail_source(requests: &[ThumbnailRequest]) {
    // Items without any artwork URL are expected when the source library does
    // not have a thumbnail for that entry.  Log at info level (not warning) and
    // cap the output to avoid flooding the diagnostic ring with identical lines.
    const MAX_LOG_ENTRIES: usize = 10;
    let missing: Vec<_> = requests
        .iter()
        .filter(|r| {
            r.primary_url.is_empty() && r.fallback_url.is_empty() && r.alternate_url.is_empty()
        })
        .collect();
    if missing.is_empty() {
        return;
    }
    let logged = missing.len().min(MAX_LOG_ENTRIES);
    for request in &missing[..logged] {
        let short_id = request.id.chars().take(8).collect::<String>();
        crate::diagnostics::GLOBAL_LOG.i(
            "Thumbnail",
            &format!(
                "record {short_id} ({provider}): no artwork URL in source data",
                provider = if request.provider.is_empty() {
                    "?"
                } else {
                    &request.provider
                },
            ),
        );
    }
    if missing.len() > MAX_LOG_ENTRIES {
        crate::diagnostics::GLOBAL_LOG.i(
            "Thumbnail",
            &format!(
                "… {} more records have no artwork URL (suppressed)",
                missing.len() - MAX_LOG_ENTRIES
            ),
        );
    }
}

pub fn log_artwork_stats(label: &str, images: usize) {
    let stats = crate::thumbnails::take_artwork_stats();
    if stats.cache_hits + stats.downloads + stats.decodes == 0 {
        return;
    }
    crate::log_debug(&format!(
        "{label}: {images} image(s): {} cache hit(s), {} download(s), {} decode(s) in {} ms",
        stats.cache_hits,
        stats.downloads,
        stats.decodes,
        stats.decode_micros / 1000
    ));
}

/// Snapshot of the grid the thumbnail updates write into, plus the key -> row
/// index map. Both the first and the retry round take it once per batch
/// instead of rescanning the whole model for every thumbnail.
fn thumbnail_grid(
    ui: &MainWindow,
) -> (
    slint::ModelRc<VideoCardData>,
    slint::ModelRc<VideoCardRowData>,
    i32,
    HashMap<String, usize>,
) {
    let items = ui.get_catalog_items();
    let mut index_by_key = HashMap::new();
    for index in 0..items.row_count() {
        if let Some(card) = items.row_data(index) {
            index_by_key
                .entry(card_thumbnail_key(&card))
                .or_insert(index);
        }
    }
    (
        items,
        ui.get_catalog_rows(),
        ui.get_catalog_column_count(),
        index_by_key,
    )
}

pub fn refresh_catalog_thumbnails_async(
    ui: slint::Weak<MainWindow>,
    cards: Vec<VideoCardData>,
    token: String,
    _current_items: Arc<Mutex<Vec<TvItem>>>,
    generation: Option<(Arc<AtomicU64>, u64)>,
) {
    let requests = cards.iter().map(ThumbnailRequest::from).collect::<Vec<_>>();
    log_records_without_thumbnail_source(&requests);
    std::thread::spawn(move || {
        let mut retry_requests = Vec::new();
        for start in (0..requests.len()).step_by(THUMBNAIL_BATCH_SIZE) {
            if generation.as_ref().is_some_and(|(generation, request_id)| {
                !thumbnail_generation_is_current(generation, *request_id)
            }) {
                break;
            }
            let end = (start + THUMBNAIL_BATCH_SIZE).min(requests.len());
            let outcomes = fetch_thumbnail_batch_outcomes(&requests[start..end], Some(&token));
            let successful_offsets = outcomes
                .iter()
                .map(|(offset, _)| *offset)
                .collect::<Vec<_>>();
            retry_requests.extend(
                outcomes
                    .iter()
                    .filter(|(_, outcome)| outcome.thumbnail.is_none() && outcome.transient)
                    .map(|(offset, _)| requests[start + *offset].clone()),
            );
            let thumbnails = outcomes
                .into_iter()
                .filter_map(|(offset, outcome)| outcome.thumbnail.map(|t| (offset, t)))
                .collect::<Vec<_>>();
            let source_available = requests[start..end]
                .iter()
                .map(|request| {
                    !request.primary_url.is_empty()
                        || !request.fallback_url.is_empty()
                        || !request.alternate_url.is_empty()
                })
                .collect::<Vec<_>>();
            let batch_requests = requests[start..end].to_vec();
            let generation = generation.clone();
            let ui = ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if generation.as_ref().is_some_and(|(generation, request_id)| {
                    !thumbnail_generation_is_current(generation, *request_id)
                }) {
                    return;
                }
                if let Some(ui) = ui.upgrade() {
                    // One index map per batch: the previous code cloned the
                    // whole model and scanned it again for every thumbnail.
                    let (items, rows, columns, index_by_key) = thumbnail_grid(&ui);
                    for (offset, thumbnail) in thumbnails {
                        if let Some(request) = batch_requests.get(offset)
                            && let Some(index) =
                                index_by_key.get(&request_thumbnail_key(request)).copied()
                        {
                            update_catalog_thumbnail_at(
                                &ui, &items, &rows, columns, index, request, &thumbnail,
                            );
                        }
                    }
                    for offset in 0..(end - start) {
                        if successful_offsets.contains(&offset) {
                            continue;
                        }
                        if let Some(request) = batch_requests.get(offset) {
                            let state = no_thumbnail_state(
                                source_available.get(offset).copied().unwrap_or(false),
                            );
                            if let Some(index) =
                                index_by_key.get(&request_thumbnail_key(request)).copied()
                            {
                                update_thumbnail_state(&ui, index, &request.id, state, false);
                            }
                        }
                    }
                }
            });
        }
        log_artwork_stats("catalog thumbnails", requests.len());

        // Bounded background recovery for transient outages (timeout, 429,
        // 5xx): a few delayed rounds on this worker thread, never on the UI
        // thread, and never persisted as a success when they keep failing.
        for _round in 0..THUMBNAIL_RETRY_ROUNDS {
            if retry_requests.is_empty() {
                break;
            }
            std::thread::sleep(THUMBNAIL_RETRY_DELAY);
            if generation.as_ref().is_some_and(|(generation, request_id)| {
                !thumbnail_generation_is_current(generation, *request_id)
            }) {
                break;
            }
            let mut next_retry = Vec::new();
            for start in (0..retry_requests.len()).step_by(THUMBNAIL_BATCH_SIZE) {
                let end = (start + THUMBNAIL_BATCH_SIZE).min(retry_requests.len());
                let outcomes =
                    fetch_thumbnail_batch_outcomes(&retry_requests[start..end], Some(&token));
                for (offset, outcome) in &outcomes {
                    if outcome.thumbnail.is_none() && outcome.transient {
                        next_retry.push(retry_requests[start + *offset].clone());
                    }
                }
                let batch = retry_requests[start..end].to_vec();
                let generation = generation.clone();
                let ui = ui.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if generation.as_ref().is_some_and(|(generation, request_id)| {
                        !thumbnail_generation_is_current(generation, *request_id)
                    }) {
                        return;
                    }
                    let Some(ui) = ui.upgrade() else { return };
                    let (items, rows, columns, index_by_key) = thumbnail_grid(&ui);
                    for (offset, outcome) in outcomes {
                        let Some(request) = batch.get(offset) else {
                            continue;
                        };
                        let Some(thumbnail) = outcome.thumbnail else {
                            continue;
                        };
                        if let Some(index) =
                            index_by_key.get(&request_thumbnail_key(request)).copied()
                        {
                            update_catalog_thumbnail_at(
                                &ui, &items, &rows, columns, index, request, &thumbnail,
                            );
                        }
                    }
                });
            }
            retry_requests = next_retry;
        }
    });
}

pub fn refresh_channel_thumbnails_async(
    ui: slint::Weak<MainWindow>,
    cards: Vec<VideoCardData>,
    _current_items: Arc<Mutex<Vec<TvItem>>>,
    generation: Arc<AtomicU64>,
    request_id: u64,
) {
    let requests = cards.iter().map(ThumbnailRequest::from).collect::<Vec<_>>();
    log_records_without_thumbnail_source(&requests);
    std::thread::spawn(move || {
        for start in (0..requests.len()).step_by(THUMBNAIL_BATCH_SIZE) {
            if !thumbnail_generation_is_current(&generation, request_id) {
                break;
            }
            let end = (start + THUMBNAIL_BATCH_SIZE).min(requests.len());
            let thumbnails = fetch_thumbnail_batch(&requests[start..end], None);
            let successful_offsets = thumbnails
                .iter()
                .map(|(offset, _)| *offset)
                .collect::<Vec<_>>();
            let source_available = requests[start..end]
                .iter()
                .map(|request| {
                    !request.primary_url.is_empty()
                        || !request.fallback_url.is_empty()
                        || !request.alternate_url.is_empty()
                })
                .collect::<Vec<_>>();
            let batch_requests = requests[start..end].to_vec();
            let generation = generation.clone();
            let ui = ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if !thumbnail_generation_is_current(&generation, request_id) {
                    return;
                }
                if let Some(ui) = ui.upgrade() {
                    let items = ui.get_channel_items();
                    let rows = ui.get_channel_rows();
                    let columns = ui.get_channel_column_count();
                    let mut index_by_key = HashMap::new();
                    for index in 0..items.row_count() {
                        if let Some(card) = items.row_data(index) {
                            index_by_key
                                .entry(card_thumbnail_key(&card))
                                .or_insert(index);
                        }
                    }
                    for (offset, thumbnail) in thumbnails {
                        if let Some(request) = batch_requests.get(offset)
                            && let Some(index) =
                                index_by_key.get(&request_thumbnail_key(request)).copied()
                        {
                            update_channel_thumbnail_at(
                                &ui, &items, &rows, columns, index, request, &thumbnail,
                            );
                        }
                    }
                    for offset in 0..(end - start) {
                        if successful_offsets.contains(&offset) {
                            continue;
                        }
                        if let Some(request) = batch_requests.get(offset) {
                            let state = no_thumbnail_state(
                                source_available.get(offset).copied().unwrap_or(false),
                            );
                            if let Some(index) =
                                index_by_key.get(&request_thumbnail_key(request)).copied()
                            {
                                update_thumbnail_state(&ui, index, &request.id, state, true);
                            }
                        }
                    }
                }
            });
        }
        log_artwork_stats("channel thumbnails", requests.len());
    });
}
