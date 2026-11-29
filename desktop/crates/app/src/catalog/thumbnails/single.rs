//! Per-card thumbnail transitions: applying a fetched image to the catalog,
//! channel or home model and driving the retry/refresh entry points.
use super::super::search_section_bucket;
use super::pipeline::fetch_card_thumbnail;
use super::*;
use crate::{MainWindow, VideoCardData, VideoCardRowData};
use slint::Model;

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

pub(super) fn update_catalog_thumbnail_at(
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

pub(super) fn update_channel_thumbnail_at(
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

pub(super) fn update_thumbnail_state(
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
