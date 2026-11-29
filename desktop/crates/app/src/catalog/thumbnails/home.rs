//! Home-shelf thumbnails: applying artwork to the home card rows and the
//! background refresh that keeps them filled in.
use super::pipeline::{
    fetch_card_thumbnail, fetch_thumbnail_batch_outcomes, log_artwork_stats,
    log_records_without_thumbnail_source,
};
use super::*;
use crate::{MainWindow, VideoCardData};
use slint::Model;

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
