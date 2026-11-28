//! Channel pagination: the "Load More" path and the filter/sort refresh it feeds.
use super::*;

use crate::MainWindow;
use crate::catalog::{
    append_channel_page, filter_catalog_items, refresh_channel_thumbnails_async,
    set_channel_catalog, tv_item_to_card,
};
use adult_hub_client::TvItem;
use slint::ComponentHandle;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::category::run_channel_category_worker;
use super::search::filter_sort_channel_items;

/// Pagination fetch on a worker thread: the resolver history call, the cursor and
/// cache update, then the appended cards. The bundle is destructured back into
/// the plain names the body uses.
fn run_channel_pagination_worker(
    weak: slint::Weak<MainWindow>,
    state: ChannelHandlerState,
    request_id: u64,
    chan_id: String,
    offset: Option<i64>,
    query: String,
) {
    let ChannelHandlerState {
        local_store,
        credential_store,
        resolver,
        cached_catalog,
        current_channel_id,
        channel_generation,
        category_ids: _,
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

    let mut new_items = Vec::new();
    let mut next_offset = None;
    let mut has_more = false;
    let mut load_error = if res_url.is_empty() {
        Some((
            "connection".to_owned(),
            "Resolver URL is not configured.".to_owned(),
        ))
    } else {
        None
    };

    if !res_url.is_empty() {
        match resolver.get_channel_history(&res_url, &chan_id, 20, offset) {
            Ok(hist) => {
                next_offset = hist.next_offset_id;
                has_more = hist.has_more;
                for v in hist.videos {
                    new_items.push(TvItem::from(v));
                }
            }
            Err(error) => {
                load_error = Some((
                    resolver_error_kind(&error).to_owned(),
                    resolver_error_summary(&error),
                ));
            }
        }
    }

    if channel_generation.load(Ordering::SeqCst) != request_id
        || *current_channel_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            != chan_id
    {
        return;
    }

    let filtered_new = filter_catalog_items(new_items, &local_store);
    *channel_offset_id
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = next_offset;

    let mut all_channel_items = channel_items_cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for item in &filtered_new {
        if !all_channel_items
            .iter()
            .any(|existing| existing.id == item.id)
        {
            all_channel_items.push(item.clone());
        }
    }

    channel_cache_map
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            chan_id.clone(),
            ChannelCacheEntry {
                items: all_channel_items.clone(),
                next_offset,
                has_more,
            },
        );

    let display_items = filter_sort_channel_items(
        all_channel_items.clone(),
        &query,
        *channel_duration_filter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        *channel_sort_mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    let refresh_items = channel_items_cache.clone();
    let refresh_generation = channel_generation.clone();
    let error_kind = load_error.as_ref().map(|(kind, _)| kind.clone());
    let error_details = load_error.map(|(_, details)| details).unwrap_or_default();

    // Merge into cached_catalog
    {
        let mut cat_lock = cached_catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for it in &filtered_new {
            if !cat_lock.iter().any(|x| x.id == it.id) {
                cat_lock.push(it.clone());
            }
        }
    }

    let current_channel_id_loop = current_channel_id.clone();
    slint::invoke_from_event_loop(move || {
        let Some(ui) = weak.upgrade() else { return };
        if channel_generation.load(Ordering::SeqCst) != request_id
            || *current_channel_id_loop.lock().unwrap_or_else(std::sync::PoisonError::into_inner) != chan_id
        {
            return;
        }
        let cards = display_items
            .iter()
            .map(tv_item_to_card)
            .collect::<Vec<_>>();
        append_channel_page(&ui, cards.clone());
        ui.set_channel_has_more(has_more);
        ui.set_channel_loading(false);
        if let Some(error_kind) = error_kind {
            ui.set_channel_error_kind(error_kind.clone().into());
            ui.set_channel_error_message(if error_kind == "access-denied" {
                "The Resolver denied access. Check the account and permissions configured for this channel.".into()
            } else {
                "Could not load more channel videos. Check the connection and retry.".into()
            });
            ui.set_channel_error_details(error_details.into());
        }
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

pub(super) fn install_channel_browse_handlers(ui: &MainWindow, state: &ChannelHandlerState) {
    let local_store = state.local_store.clone();
    let channel_items_cache = state.channel_items_cache.clone();
    let category_ids = state.category_ids.clone();
    let current_channel_id = state.current_channel_id.clone();
    let channel_offset_id = state.channel_offset_id.clone();
    let channel_generation = state.channel_generation.clone();
    let channel_cache_map = state.channel_cache_map.clone();
    let channel_sort_mode = state.channel_sort_mode.clone();
    let channel_duration_filter = state.channel_duration_filter.clone();

    // Select Channel Category
    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        let current_channel_id = current_channel_id.clone();
        let category_ids = category_ids.clone();
        let channel_offset_id = channel_offset_id.clone();
        let channel_items_cache = channel_items_cache.clone();
        let channel_generation = channel_generation.clone();
        let channel_sort_mode = channel_sort_mode.clone();
        let channel_duration_filter = channel_duration_filter.clone();

        let channel_cache_map_sel = channel_cache_map.clone();
        let owned_state = ChannelHandlerState::clone(state);
        ui.on_select_channel_category(move |cat| {
            let Some(ui) = weak.upgrade() else { return };
            let cat_str = cat.to_string();
            if cat_str.is_empty() {
                ui.set_active_channel_category("".into());
                set_channel_catalog(&ui, vec![]);
                ui.set_channel_loading(false);
                return;
            }

            ui.set_active_channel_category(cat.clone());
            ui.set_channel_scroll_y(0.0);
            ui.set_channel_error_message("".into());
            ui.set_channel_error_kind("".into());
            ui.set_channel_error_details("".into());
            ui.set_channel_error_details_visible(false);

            let is_all = cat_str.eq_ignore_ascii_case("all channels");
            let chan_id = if is_all {
                local_store.set_selected_channel(None).ok();
                "main".to_string()
            } else {
                local_store.set_selected_channel(Some(&cat_str)).ok();
                category_ids
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get(&cat_str)
                    .cloned()
                    .unwrap_or_else(|| cat_str.to_lowercase().replace(' ', "_"))
            };
            *current_channel_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = chan_id.clone();
            *channel_offset_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            let request_id = channel_generation.fetch_add(1, Ordering::SeqCst) + 1;

            // Check cache first for instant display
            let cached_entry = channel_cache_map_sel
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&chan_id)
                .cloned();
            if let Some(entry) = cached_entry {
                *channel_items_cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = entry.items.clone();
                *channel_offset_id
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = entry.next_offset;
                let display_items = filter_sort_channel_items(
                    filter_catalog_items(entry.items.clone(), &local_store),
                    ui.get_channel_search_query().as_str(),
                    *channel_duration_filter
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                    *channel_sort_mode
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                );
                let cards = display_items
                    .iter()
                    .map(tv_item_to_card)
                    .collect::<Vec<_>>();
                set_channel_catalog(&ui, cards.clone());
                ui.set_channel_has_more(entry.has_more);
                ui.set_channel_loading(false);
                refresh_channel_thumbnails_async(
                    weak.clone(),
                    cards,
                    channel_items_cache.clone(),
                    channel_generation.clone(),
                    request_id,
                );
                return;
            }

            // Not in cache: immediately clear previous cards so user does NOT see old items under new header!
            set_channel_catalog(&ui, vec![]);
            *channel_items_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Vec::new();
            ui.set_channel_loading(true);
            ui.set_channel_search_query("".into());

            let weak = weak.clone();
            let worker_state = owned_state.clone();
            std::thread::spawn(move || {
                run_channel_category_worker(
                    weak,
                    worker_state,
                    request_id,
                    chan_id,
                    is_all,
                    cat_str,
                );
            });
        });
    }

    // 2. Load More Channel Videos (Pagination)
    {
        let weak = ui.as_weak();
        let owned_state = ChannelHandlerState::clone(state);

        ui.on_load_more_channel_videos(move || {
            let Some(ui) = weak.upgrade() else { return };
            let chan_id = owned_state
                .current_channel_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if chan_id == "main" || chan_id.is_empty() {
                ui.set_channel_loading(false);
                ui.set_channel_has_more(false);
                return;
            }
            ui.set_channel_loading(true);

            let weak = weak.clone();
            let query = ui.get_channel_search_query().to_string();
            let chan_id = owned_state
                .current_channel_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let offset = *owned_state
                .channel_offset_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let request_id = owned_state.channel_generation.load(Ordering::SeqCst);

            let worker_state = owned_state.clone();
            std::thread::spawn(move || {
                run_channel_pagination_worker(
                    weak,
                    worker_state,
                    request_id,
                    chan_id,
                    offset,
                    query,
                );
            });
        });
    }
}

pub(super) fn apply_channel_filter_and_refresh(
    ui: &MainWindow,
    weak: &slint::Weak<MainWindow>,
    channel_items_cache: &Arc<Mutex<Vec<TvItem>>>,
    channel_generation: &Arc<AtomicU64>,
    duration_filter: u8,
    sort_mode: u8,
) {
    let request_id = channel_generation.fetch_add(1, Ordering::SeqCst) + 1;
    ui.set_channel_loading(false);
    let items = filter_sort_channel_items(
        channel_items_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone(),
        ui.get_channel_search_query().as_str(),
        duration_filter,
        sort_mode,
    );
    let cards = items.iter().map(tv_item_to_card).collect::<Vec<_>>();
    set_channel_catalog(ui, cards.clone());
    refresh_channel_thumbnails_async(
        weak.clone(),
        cards,
        channel_items_cache.clone(),
        channel_generation.clone(),
        request_id,
    );
}
