//! Thumbnail pipeline: request deduplication, the bounded fetch batches and the
//! model updates that apply a decoded image to a visible card.
use crate::{MainWindow, VideoCardData, VideoCardRowData};
use adult_hub_client::TvItem;
use slint::Model;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use super::search_section_bucket;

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

fn update_catalog_thumbnail(
    ui: &MainWindow,
    index: usize,
    request: &ThumbnailRequest,
    thumbnail: &FetchedThumbnail,
) {
    let items = ui.get_catalog_items();
    let rows = ui.get_catalog_rows();
    update_catalog_thumbnail_at(
        ui,
        &items,
        &rows,
        ui.get_catalog_column_count(),
        index,
        request,
        thumbnail,
    );
}

fn update_catalog_thumbnail_at(
    ui: &MainWindow,
    items: &slint::ModelRc<VideoCardData>,
    rows: &slint::ModelRc<VideoCardRowData>,
    column_count: i32,
    index: usize,
    request: &ThumbnailRequest,
    thumbnail: &FetchedThumbnail,
) {
    let Some(mut card) = items.row_data(index) else {
        return;
    };
    if !thumbnail_request_matches_card(request, &card) {
        return;
    }
    let image = crate::thumbnails::remember_artwork_image(
        &thumbnail.url,
        crate::thumbnails::CARD_ARTWORK_WIDTH,
        &thumbnail.artwork,
    );
    card.thumbnail = image;
    card.thumbnail_state = "ready".into();
    card.has_thumbnail = true;
    items.set_row_data(index, card.clone());
    sync_search_section_card(ui, &card);

    let columns = column_count.max(1) as usize;
    let row_index = index / columns;
    if let Some(mut row) = rows.row_data(row_index) {
        match index % columns {
            0 => row.card_0 = card,
            1 => row.card_1 = card,
            2 => row.card_2 = card,
            3 => row.card_3 = card,
            4 => row.card_4 = card,
            5 => row.card_5 = card,
            6 => row.card_6 = card,
            _ => row.card_7 = card,
        }
        rows.set_row_data(row_index, row);
    }
}

fn update_channel_thumbnail(
    ui: &MainWindow,
    index: usize,
    request: &ThumbnailRequest,
    thumbnail: &FetchedThumbnail,
) {
    let items = ui.get_channel_items();
    let rows = ui.get_channel_rows();
    update_channel_thumbnail_at(
        ui,
        &items,
        &rows,
        ui.get_channel_column_count(),
        index,
        request,
        thumbnail,
    );
}

fn update_channel_thumbnail_at(
    _ui: &MainWindow,
    items: &slint::ModelRc<VideoCardData>,
    rows: &slint::ModelRc<VideoCardRowData>,
    column_count: i32,
    index: usize,
    request: &ThumbnailRequest,
    thumbnail: &FetchedThumbnail,
) {
    let Some(mut card) = items.row_data(index) else {
        return;
    };
    if !thumbnail_request_matches_card(request, &card) {
        return;
    }
    let image = crate::thumbnails::remember_artwork_image(
        &thumbnail.url,
        crate::thumbnails::CARD_ARTWORK_WIDTH,
        &thumbnail.artwork,
    );
    card.thumbnail = image;
    card.thumbnail_state = "ready".into();
    card.has_thumbnail = true;
    items.set_row_data(index, card.clone());

    let columns = column_count.max(1) as usize;
    let row_index = index / columns;
    if let Some(mut row) = rows.row_data(row_index) {
        match index % columns {
            0 => row.card_0 = card,
            1 => row.card_1 = card,
            2 => row.card_2 = card,
            3 => row.card_3 = card,
            4 => row.card_4 = card,
            5 => row.card_5 = card,
            6 => row.card_6 = card,
            _ => row.card_7 = card,
        }
        rows.set_row_data(row_index, row);
    }
}

fn update_thumbnail_state(
    ui: &MainWindow,
    index: usize,
    expected_id: &str,
    state: &str,
    channel: bool,
) {
    let (items, rows, columns) = if channel {
        (
            ui.get_channel_items(),
            ui.get_channel_rows(),
            ui.get_channel_column_count().max(1) as usize,
        )
    } else {
        (
            ui.get_catalog_items(),
            ui.get_catalog_rows(),
            ui.get_catalog_column_count().max(1) as usize,
        )
    };
    let Some(mut card) = items.row_data(index) else {
        return;
    };
    if card.id != expected_id {
        return;
    }
    card.thumbnail_state = state.into();
    items.set_row_data(index, card.clone());
    if !channel {
        sync_search_section_card(ui, &card);
    }

    let row_index = index / columns;
    if let Some(mut row) = rows.row_data(row_index) {
        match index % columns {
            0 => row.card_0 = card,
            1 => row.card_1 = card,
            2 => row.card_2 = card,
            3 => row.card_3 = card,
            4 => row.card_4 = card,
            5 => row.card_5 = card,
            6 => row.card_6 = card,
            _ => row.card_7 = card,
        }
        rows.set_row_data(row_index, row);
    }
}

/// Patch one card in the "All" tab's per-type mirror after an in-place update
/// (thumbnail arrival). The section models are separate from catalog-items, so
/// without this the All tab keeps placeholders. Patching the single matching
/// row avoids rebuilding every section model for each downloaded thumbnail.
fn sync_search_section_card(ui: &MainWindow, card: &VideoCardData) {
    if !(ui.get_is_catalog_search_results() && ui.get_search_results_filter() == "all") {
        return;
    }
    let model = match search_section_bucket(&card.provider) {
        1 => ui.get_search_performers_section(),
        2 => ui.get_search_studios_section(),
        3 => ui.get_search_tags_section(),
        4 => ui.get_search_channels_section(),
        _ => ui.get_search_movies_section(),
    };
    if let Some(index) = (0..model.row_count()).find(|index| {
        model
            .row_data(*index)
            .is_some_and(|section_card| section_card.id == card.id)
    }) {
        model.set_row_data(index, card.clone());
    }
}

pub fn retry_thumbnail_async(
    ui: slint::Weak<MainWindow>,
    request: ThumbnailRequest,
    token: Option<String>,
    channel: bool,
) {
    let Some(handle) = ui.upgrade() else { return };
    let items = if channel {
        handle.get_channel_items()
    } else {
        handle.get_catalog_items()
    };
    let Some(index) = card_index_by_request(&items, &request) else {
        return;
    };
    if request.primary_url.is_empty()
        && request.fallback_url.is_empty()
        && request.alternate_url.is_empty()
    {
        update_thumbnail_state(&handle, index, &request.id, "missing", channel);
        return;
    }

    update_thumbnail_state(&handle, index, &request.id, "loading", channel);
    let weak = ui.clone();
    std::thread::spawn(move || {
        invalidate_thumbnail_request_cache(&request);
        let thumbnail = fetch_card_thumbnail(&request, token.as_deref());
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            let items = if channel {
                ui.get_channel_items()
            } else {
                ui.get_catalog_items()
            };
            let Some(index) = card_index_by_request(&items, &request) else {
                return;
            };
            if let Some(thumbnail) = thumbnail {
                if channel {
                    update_channel_thumbnail(&ui, index, &request, &thumbnail);
                } else {
                    update_catalog_thumbnail(&ui, index, &request, &thumbnail);
                }
            } else {
                update_thumbnail_state(&ui, index, &request.id, "failed", channel);
            }
        });
    });
}

fn home_thumbnail_models(ui: &MainWindow) -> Vec<slint::ModelRc<VideoCardData>> {
    let mut models = vec![
        ui.get_home_resume_items(),
        ui.get_home_history_items(),
        ui.get_home_latest_items(),
        ui.get_home_random_items(),
        ui.get_home_performer_items(),
    ];
    let shelves = ui.get_home_category_shelves();
    for index in 0..shelves.row_count() {
        if let Some(shelf) = shelves.row_data(index) {
            models.push(shelf.items);
        }
    }
    models
}

fn update_home_thumbnail_state(ui: &MainWindow, request: &ThumbnailRequest, state: &str) {
    for model in home_thumbnail_models(ui) {
        for index in 0..model.row_count() {
            let Some(mut card) = model.row_data(index) else {
                continue;
            };
            if !thumbnail_request_matches_card(request, &card) {
                continue;
            }
            card.thumbnail_state = state.into();
            model.set_row_data(index, card);
        }
    }
}

pub fn retry_home_thumbnail_async(
    ui: slint::Weak<MainWindow>,
    request: ThumbnailRequest,
    token: Option<String>,
) {
    let Some(handle) = ui.upgrade() else { return };
    update_home_thumbnail_state(&handle, &request, "loading");
    if request.primary_url.is_empty()
        && request.fallback_url.is_empty()
        && request.alternate_url.is_empty()
    {
        update_home_thumbnail_state(&handle, &request, "missing");
        return;
    }
    std::thread::spawn(move || {
        invalidate_thumbnail_request_cache(&request);
        let thumbnail = fetch_card_thumbnail(&request, token.as_deref());
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = ui.upgrade() else { return };
            for model in home_thumbnail_models(&ui) {
                for index in 0..model.row_count() {
                    let Some(mut card) = model.row_data(index) else {
                        continue;
                    };
                    if !thumbnail_request_matches_card(&request, &card) {
                        continue;
                    }
                    if let Some(thumbnail) = thumbnail.as_ref() {
                        card.thumbnail = crate::thumbnails::remember_artwork_image(
                            &thumbnail.url,
                            crate::thumbnails::CARD_ARTWORK_WIDTH,
                            &thumbnail.artwork,
                        );
                        card.thumbnail_state = "ready".into();
                        card.has_thumbnail = true;
                    } else {
                        card.thumbnail_state = "failed".into();
                    }
                    model.set_row_data(index, card);
                }
            }
        });
    });
}

fn apply_home_thumbnail(ui: &MainWindow, request: &ThumbnailRequest, thumbnail: &FetchedThumbnail) {
    let image = crate::thumbnails::remember_artwork_image(
        &thumbnail.url,
        crate::thumbnails::CARD_ARTWORK_WIDTH,
        &thumbnail.artwork,
    );
    for model in home_thumbnail_models(ui) {
        for index in 0..model.row_count() {
            let Some(mut card) = model.row_data(index) else {
                continue;
            };
            if !thumbnail_request_matches_card(request, &card) {
                continue;
            }
            card.thumbnail = image.clone();
            card.thumbnail_state = "ready".into();
            card.has_thumbnail = true;
            model.set_row_data(index, card);
        }
    }
}

/// Fill the Home shelves in batches on a worker thread. Card builders no longer
/// decode artwork, so this is the only path that attaches artwork to Home.
pub fn refresh_home_thumbnails_async(ui: slint::Weak<MainWindow>, token: Option<String>) {
    let Some(handle) = ui.upgrade() else { return };
    let mut requests = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for model in home_thumbnail_models(&handle) {
        for index in 0..model.row_count() {
            let Some(card) = model.row_data(index) else {
                continue;
            };
            if card.has_thumbnail {
                continue;
            }
            let request = ThumbnailRequest::from(&card);
            if request.primary_url.is_empty()
                && request.fallback_url.is_empty()
                && request.alternate_url.is_empty()
            {
                continue;
            }
            if seen.insert(request_thumbnail_key(&request)) {
                requests.push(request);
            }
        }
    }
    if requests.is_empty() {
        return;
    }
    log_records_without_thumbnail_source(&requests);
    std::thread::spawn(move || {
        for start in (0..requests.len()).step_by(THUMBNAIL_BATCH_SIZE) {
            let end = (start + THUMBNAIL_BATCH_SIZE).min(requests.len());
            let outcomes = fetch_thumbnail_batch_outcomes(&requests[start..end], token.as_deref());
            let batch = requests[start..end].to_vec();
            let ui = ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = ui.upgrade() else { return };
                for (offset, outcome) in outcomes {
                    let Some(request) = batch.get(offset) else {
                        continue;
                    };
                    match outcome.thumbnail {
                        Some(thumbnail) => apply_home_thumbnail(&ui, request, &thumbnail),
                        None => update_home_thumbnail_state(
                            &ui,
                            request,
                            if outcome.transient {
                                "loading"
                            } else {
                                "failed"
                            },
                        ),
                    }
                }
            });
        }
        log_artwork_stats("home thumbnails", requests.len());
    });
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

fn log_records_without_thumbnail_source(requests: &[ThumbnailRequest]) {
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
