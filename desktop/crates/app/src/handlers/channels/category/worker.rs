//! Channel-category fetch worker: resolver call, paging cursor and card refresh.

use super::super::cache::ChannelCacheEntry;
use super::super::search::filter_sort_channel_items;
use super::super::*;
use super::predicates;
use crate::MainWindow;
use crate::catalog::{
    CatalogFilterSet, filter_catalog_items_with, refresh_channel_thumbnails_async,
    set_channel_catalog, tv_item_to_card,
};
use crate::handlers::browsing::duration_bucket_accepts;
use adult_hub_client::TvItem;
use slint::ComponentHandle;
use std::sync::atomic::Ordering;

/// Filters one freshly fetched page into the accumulated results and counts
/// how many of the kept items pass the duration bucket, so the fill loop can
/// decide whether to fetch another page without re-filtering (or cloning) the
/// whole accumulated vector.
fn absorb_page(
    filters: &CatalogFilterSet,
    duration_filter: u8,
    page: Vec<TvItem>,
    filtered: &mut Vec<TvItem>,
    fetched_any: &mut bool,
    visible_count: &mut usize,
) {
    if !page.is_empty() {
        *fetched_any = true;
    }
    let kept = filter_catalog_items_with(filters, page);
    *visible_count += kept
        .iter()
        .filter(|item| duration_bucket_accepts(duration_filter, item.runtime_ticks))
        .count();
    filtered.extend(kept);
}

/// Category selection and paging for the channel grid.
/// Channel-category fetch on a worker thread: resolver call, paging cursor
/// update and the card refresh. The bundle is destructured back into the plain
/// names the body uses.
pub(crate) fn run_channel_category_worker(
    weak: slint::Weak<MainWindow>,
    state: ChannelHandlerState,
    request_id: u64,
    chan_id: String,
    is_all: bool,
    cat_str: String,
) {
    let ChannelHandlerState {
        local_store,
        credential_store,
        resolver,
        cached_catalog,
        current_channel_id,
        channel_generation,
        category_ids,
        channel_offset_id,
        channel_items_cache,
        channel_cache_map,
        channel_sort_mode,
        channel_duration_filter,
        saved_sort_mode: _,
    } = state;
    let res_url = local_store
        .get_setting("resolver_base_url")
        .ok()
        .flatten()
        .or_else(|| credential_store.get().ok().flatten().map(|s| s.server_url))
        .unwrap_or_default();

    if res_url.is_empty() {
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                if channel_generation.load(Ordering::SeqCst) == request_id
                    && *current_channel_id
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        == chan_id
                {
                    ui.set_channel_loading(false);
                    ui.set_channel_error_kind("connection".into());
                    ui.set_channel_error_message(
                                    "Resolver URL is not configured. Add it in Settings to load channel videos.".into(),
                                );
                }
            }
        });
        return;
    }

    if is_all {
        let categories = match resolver.get_categories(&res_url) {
            Ok(cats) => cats,
            Err(err) => {
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        if channel_generation.load(Ordering::SeqCst) == request_id
                            && *current_channel_id
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                == chan_id
                        {
                            ui.set_channel_loading(false);
                            ui.set_channel_error_kind(resolver_error_kind(&err).into());
                            ui.set_channel_error_message(
                                format!(
                                    "Could not load channel categories: {}.",
                                    resolver_error_summary(&err)
                                )
                                .into(),
                            );
                        }
                    }
                });
                return;
            }
        };

        let hidden = local_store.get_hidden_channels().unwrap_or_default();
        let mut ids = category_ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ids.extend(predicates::category_id_index(&categories));
        drop(ids);

        let visible_categories: Vec<_> = categories
            .into_iter()
            .filter(|category| !hidden.iter().any(|id| id == &category.id))
            .collect();

        // The tag/channel filters are read once for the whole pass; every
        // partial update filters only the freshly fetched items and appends.
        let filters = CatalogFilterSet::from_store(&local_store);
        let mut filtered: Vec<TvItem> = Vec::new();
        let mut seen_ids = std::collections::HashSet::new();

        // Stream results incrementally from each category
        for cat in visible_categories.iter().take(6) {
            if channel_generation.load(Ordering::SeqCst) != request_id
                || *current_channel_id
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    != "main"
            {
                return;
            }

            let cat_videos = if let Some(cached) = channel_cache_map
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&cat.id)
            {
                cached.items.clone()
            } else {
                let fetched =
                    if let Ok(history) = resolver.get_channel_history(&res_url, &cat.id, 8, None) {
                        history
                            .videos
                            .into_iter()
                            .map(TvItem::from)
                            .collect::<Vec<_>>()
                    } else if let Ok(videos) =
                        resolver.get_category_videos(&res_url, &cat.id, 1, "recent", None)
                    {
                        videos.into_iter().map(TvItem::from).collect::<Vec<_>>()
                    } else {
                        Vec::new()
                    };
                if !fetched.is_empty() {
                    channel_cache_map
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .insert(
                            cat.id.clone(),
                            ChannelCacheEntry {
                                items: fetched.clone(),
                                next_offset: None,
                                has_more: false,
                            },
                        );
                }
                fetched
            };

            let mut fresh = Vec::new();
            for item in cat_videos {
                if seen_ids.insert(item.id.clone()) {
                    fresh.push(item);
                }
            }
            filtered.extend(filter_catalog_items_with(&filters, fresh));

            // Incremental update to UI as each channel finishes
            let partial_display = filter_sort_channel_items(
                filtered.clone(),
                "",
                *channel_duration_filter
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
                *channel_sort_mode
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            let weak_partial = weak.clone();
            let generation_partial = channel_generation.clone();
            let current_channel_partial = current_channel_id.clone();

            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak_partial.upgrade() {
                    if generation_partial.load(Ordering::SeqCst) == request_id
                        && *current_channel_partial
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            == "main"
                    {
                        let cards = partial_display
                            .iter()
                            .map(tv_item_to_card)
                            .collect::<Vec<_>>();
                        set_channel_catalog(&ui, cards);
                        ui.set_channel_loading(false);
                    }
                }
            });
        }

        if channel_generation.load(Ordering::SeqCst) != request_id
            || *current_channel_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                != "main"
        {
            return;
        }

        // `filtered` already carries the whole pass (incremental filtering
        // above); no re-filter of the accumulated vector is needed.
        *channel_offset_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        *channel_items_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = filtered.clone();

        channel_cache_map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                "main".to_string(),
                ChannelCacheEntry {
                    items: filtered.clone(),
                    next_offset: None,
                    has_more: false,
                },
            );

        // Merge into cached_catalog
        {
            let mut cat_lock = cached_catalog
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for it in &filtered {
                if !cat_lock.iter().any(|x| x.id == it.id) {
                    cat_lock.push(it.clone());
                }
            }
        }

        let is_empty = filtered.is_empty() && !visible_categories.is_empty();
        let display_items = filter_sort_channel_items(
            filtered,
            "",
            *channel_duration_filter
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            *channel_sort_mode
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let weak_final = weak.clone();
        let generation_final = channel_generation.clone();
        let channel_id_final = current_channel_id.clone();
        let refresh_items = channel_items_cache.clone();

        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak_final.upgrade() else {
                return;
            };
            if generation_final.load(Ordering::SeqCst) != request_id
                || *channel_id_final
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    != "main"
            {
                return;
            }
            let final_cards = display_items
                .iter()
                .map(tv_item_to_card)
                .collect::<Vec<_>>();
            set_channel_catalog(&ui, final_cards.clone());
            ui.set_channel_has_more(false);
            ui.set_channel_loading(false);
            if is_empty {
                ui.set_channel_error_kind("empty".into());
                ui.set_channel_error_message(
                    "No videos available across channel categories.".into(),
                );
            } else {
                ui.set_channel_error_kind("".into());
                ui.set_channel_error_message("".into());
            }
            refresh_channel_thumbnails_async(
                ui.as_weak(),
                final_cards,
                refresh_items,
                generation_final,
                request_id,
            );
        });
    } else {
        // Single channel fetch
        let mut effective_channel_id = chan_id.clone();
        if let Ok(categories) = resolver.get_categories(&res_url) {
            let mut ids = category_ids
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for category in &categories {
                ids.insert(category.title.clone(), category.id.clone());
            }
            if let Some(category_id) = predicates::channel_category_id(&categories, &cat_str) {
                effective_channel_id = category_id;
            }
        }

        // Incremental fill state: `filtered` accumulates only the settings
        // survivors of each fetched page, `visible_count` tracks how many of
        // them pass the duration bucket, and `fetched_any` mirrors whether the
        // Resolver produced anything at all (the stale-request cache insert
        // below keys on that, not on the filtered result).
        let mut filtered: Vec<TvItem> = Vec::new();
        let mut visible_count = 0usize;
        let mut fetched_any = false;
        let mut next_offset = None;
        let mut has_more = false;
        let mut error_kind = "";
        let mut error_message = None;
        // The tag/channel filters are read once for the whole fill operation.
        let filters = CatalogFilterSet::from_store(&local_store);
        let duration_filter = *channel_duration_filter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        match resolver.get_channel_history(&res_url, &effective_channel_id, 20, None) {
            Ok(history) => {
                next_offset = history.next_offset_id;
                has_more = history.has_more;
                absorb_page(
                    &filters,
                    duration_filter,
                    history.videos.into_iter().map(TvItem::from).collect(),
                    &mut filtered,
                    &mut fetched_any,
                    &mut visible_count,
                );
            }
            Err(history_error) => {
                match resolver.get_category_videos(
                    &res_url,
                    &effective_channel_id,
                    1,
                    "recent",
                    None,
                ) {
                    Ok(videos) => absorb_page(
                        &filters,
                        duration_filter,
                        videos.into_iter().map(TvItem::from).collect(),
                        &mut filtered,
                        &mut fetched_any,
                        &mut visible_count,
                    ),
                    Err(fallback_error) => {
                        error_kind = resolver_error_kind(&history_error);
                        error_message = Some(format!(
                            "Could not load channel history ({}); fallback request failed ({}).",
                            resolver_error_summary(&history_error),
                            resolver_error_summary(&fallback_error)
                        ));
                    }
                }
            }
        }

        let mut empty_page_attempts = 0;
        loop {
            // `visible_count` is maintained incrementally, so the growing
            // filtered vector is neither cloned nor re-filtered per page.
            if !predicates::channel_fill_should_fetch(visible_count, has_more, empty_page_attempts)
            {
                break;
            }
            let Some(offset) = next_offset else { break };
            match resolver.get_channel_history(&res_url, &effective_channel_id, 20, Some(offset)) {
                Ok(history) => {
                    if history.next_offset_id == Some(offset) {
                        has_more = false;
                        break;
                    }
                    next_offset = history.next_offset_id;
                    has_more = history.has_more;
                    absorb_page(
                        &filters,
                        duration_filter,
                        history.videos.into_iter().map(TvItem::from).collect(),
                        &mut filtered,
                        &mut fetched_any,
                        &mut visible_count,
                    );
                }
                Err(error) => {
                    error_kind = resolver_error_kind(&error);
                    error_message = Some(format!(
                        "Could not continue past filtered channel items: {}.",
                        resolver_error_summary(&error)
                    ));
                    has_more = false;
                    break;
                }
            }
            empty_page_attempts += 1;
        }

        // Strict currency check: verify BOTH request_id AND current channel ID
        if channel_generation.load(Ordering::SeqCst) != request_id
            || *current_channel_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                != chan_id
        {
            // Cache the result for future visits, but do NOT touch the UI
            if fetched_any {
                channel_cache_map
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(
                        chan_id,
                        ChannelCacheEntry {
                            items: filtered,
                            next_offset,
                            has_more,
                        },
                    );
            }
            return;
        }

        *channel_offset_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = next_offset;
        *channel_items_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = filtered.clone();

        channel_cache_map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                chan_id.clone(),
                ChannelCacheEntry {
                    items: filtered.clone(),
                    next_offset,
                    has_more,
                },
            );

        // Merge into cached_catalog
        {
            let mut cat_lock = cached_catalog
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for it in &filtered {
                if !cat_lock.iter().any(|x| x.id == it.id) {
                    cat_lock.push(it.clone());
                }
            }
        }

        let display_items = filter_sort_channel_items(
            filtered.clone(),
            "",
            *channel_duration_filter
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            *channel_sort_mode
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let refresh_items = channel_items_cache.clone();
        let refresh_generation = channel_generation.clone();
        let error_details = error_message.unwrap_or_default();
        let error_message = predicates::channel_load_error_message(error_kind, &error_details);

        slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            if channel_generation.load(Ordering::SeqCst) != request_id
                || *current_channel_id
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    != chan_id
            {
                return;
            }
            let cards = display_items
                .iter()
                .map(tv_item_to_card)
                .collect::<Vec<_>>();
            set_channel_catalog(&ui, cards.clone());
            ui.set_channel_error_message(error_message.into());
            ui.set_channel_error_kind(error_kind.into());
            ui.set_channel_error_details(error_details.into());
            ui.set_channel_has_more(has_more);
            ui.set_channel_loading(false);
            refresh_channel_thumbnails_async(
                ui.as_weak(),
                cards,
                refresh_items,
                refresh_generation,
                request_id,
            );
        })
        .ok();
    }
}
