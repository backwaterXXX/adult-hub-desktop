//! Channel category path: the sidebar list, channel switching, sort/filter
//! cycling and the first grid load. Shared state stays in `super`.
use super::*;

use crate::MainWindow;
use crate::catalog::{
    filter_catalog_items, refresh_channel_thumbnails_async, set_channel_catalog, tv_item_to_card,
};
use adult_hub_client::TvItem;
use slint::ComponentHandle;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::Ordering;

use super::pagination::apply_channel_filter_and_refresh;
use super::search::filter_sort_channel_items;

/// Loads the resolver category list for the sidebar.
pub(super) fn install_channel_category_handlers(ui: &MainWindow, state: &ChannelHandlerState) {
    let local_store = state.local_store.clone();
    let credential_store = state.credential_store.clone();
    let resolver = state.resolver.clone();
    let category_ids = state.category_ids.clone();

    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        let category_ids = category_ids.clone();
        ui.on_refresh_channel_categories(move || {
            let Some(_ui) = weak.upgrade() else { return };
            let weak = weak.clone();
            let local_store = local_store.clone();
            let credential_store = credential_store.clone();
            let resolver = resolver.clone();
            let category_ids = category_ids.clone();
            std::thread::spawn(move || {
                let res_url = local_store
                    .get_setting("resolver_base_url")
                    .ok()
                    .flatten()
                    .or_else(|| credential_store.get().ok().flatten().map(|s| s.server_url))
                    .unwrap_or_default();
                if res_url.is_empty() {
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.set_channel_error_kind("connection".into());
                            ui.set_channel_error_message(
                                "Configure a Resolver connection to load channels.".into(),
                            );
                            ui.set_channel_error_details("Resolver URL is not configured.".into());
                        }
                    });
                    return;
                }
                let categories = match resolver.get_categories(&res_url) {
                    Ok(categories) => categories,
                    Err(error) => {
                        let details = resolver_error_summary(&error);
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = weak.upgrade() {
                                ui.set_channel_error_kind("categories".into());
                                ui.set_channel_error_message(
                                    "Could not load channel categories. Check the Resolver connection and retry.".into(),
                                );
                                ui.set_channel_error_details(details.into());
                            }
                        });
                        return;
                    }
                };
                let hidden = local_store.get_hidden_channels().unwrap_or_default();
                let mut ids = HashMap::new();
                let mut names = vec![slint::SharedString::from("All Channels")];
                for category in categories {
                    if !hidden.iter().any(|id| id == &category.id) {
                        names.push(category.title.clone().into());
                    }
                    ids.insert(category.title, category.id);
                }
                *category_ids.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = ids;
                let names_clone = names.clone();
                let local_store_clone = local_store.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_channels_categories(Rc::new(slint::VecModel::from(names_clone.clone())).into());
                        if ui.get_channel_error_kind() == "categories" {
                            ui.set_channel_error_kind("".into());
                            ui.set_channel_error_message("".into());
                            ui.set_channel_error_details("".into());
                        }

                        // Restore saved single channel if known and not already selected
                        let active = ui.get_active_channel_category().to_string();
                        if active.is_empty() {
                            if let Ok(Some(saved)) = local_store_clone.get_selected_channel() {
                                if names_clone.iter().any(|n| n.as_str().eq_ignore_ascii_case(&saved) && !n.as_str().eq_ignore_ascii_case("all channels")) {
                                    ui.invoke_select_channel_category(saved.into());
                                } else {
                                    // Saved channel no longer available; clear it and remain on "Choose a channel"
                                    local_store_clone.set_selected_channel(None).ok();
                                }
                            }
                        }
                    }
                });
            });
        });
    }
}

/// Hides the open channel and moves to the next one.
pub(super) fn install_channel_switch_handler(ui: &MainWindow, state: &ChannelHandlerState) {
    let local_store = state.local_store.clone();
    let current_channel_id = state.current_channel_id.clone();
    let category_ids = state.category_ids.clone();
    let channel_items_cache = state.channel_items_cache.clone();
    let channel_cache_map = state.channel_cache_map.clone();

    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        let current_channel_id = current_channel_id.clone();
        let category_ids = category_ids.clone();
        let channel_items_cache = channel_items_cache.clone();
        let channel_cache_map = channel_cache_map.clone();
        ui.on_hide_current_channel(move || {
            let Some(ui) = weak.upgrade() else { return };
            let channel_id = current_channel_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if channel_id == "main"
                || channel_id.is_empty()
                || local_store.hide_channel(&channel_id).is_err()
            {
                return;
            }

            local_store.set_selected_channel(None).ok();
            channel_cache_map
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&channel_id);

            let mut hidden = local_store.get_hidden_channels().unwrap_or_default();
            hidden.sort();
            let hidden_model = Rc::new(slint::VecModel::from(
                hidden
                    .iter()
                    .cloned()
                    .map(slint::SharedString::from)
                    .collect::<Vec<_>>(),
            ));
            ui.set_hidden_channels_list(hidden_model.into());

            let ids = category_ids
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut visible_categories = vec![slint::SharedString::from("All Channels")];
            visible_categories.extend(
                ids.iter()
                    .filter(|(_, id)| !hidden.iter().any(|hidden_id| hidden_id == *id))
                    .map(|(title, _)| slint::SharedString::from(title.as_str())),
            );
            visible_categories[1..].sort_by_key(|title| title.to_lowercase());
            drop(ids);
            ui.set_channels_categories(Rc::new(slint::VecModel::from(visible_categories)).into());
            // Return to channel chooser rather than forcing All Channels
            *current_channel_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = String::new();
            *channel_items_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Vec::new();
            ui.set_active_channel_category("".into());
            set_channel_catalog(&ui, vec![]);
            ui.set_channel_loading(false);
        });
    }
}

/// Sort and duration-filter cycling, both persisted for the next launch.
pub(super) fn install_channel_sort_handlers(ui: &MainWindow, state: &ChannelHandlerState) {
    let local_store = state.local_store.clone();
    let channel_items_cache = state.channel_items_cache.clone();
    let channel_generation = state.channel_generation.clone();
    let channel_sort_mode = state.channel_sort_mode.clone();
    let channel_duration_filter = state.channel_duration_filter.clone();

    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        let channel_items_cache = channel_items_cache.clone();
        let channel_generation = channel_generation.clone();
        let channel_sort_mode = channel_sort_mode.clone();
        let channel_duration_filter = channel_duration_filter.clone();
        ui.on_cycle_channel_sort(move || {
            let Some(ui) = weak.upgrade() else { return };
            let next = {
                let mut mode = channel_sort_mode
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *mode = (*mode + 1) % 3;
                *mode
            };
            ui.set_channel_sort_mode(next as i32);
            let _ = local_store.set_setting(
                "channel_sort_mode",
                match next {
                    1 => "longest",
                    2 => "shortest",
                    _ => "latest",
                },
            );
            let dur_filter = *channel_duration_filter
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            apply_channel_filter_and_refresh(
                &ui,
                &weak,
                &channel_items_cache,
                &channel_generation,
                dur_filter,
                next,
            );
        });
    }

    {
        let weak = ui.as_weak();
        let channel_items_cache = channel_items_cache.clone();
        let channel_generation = channel_generation.clone();
        let channel_sort_mode = channel_sort_mode.clone();
        let channel_duration_filter = channel_duration_filter.clone();
        ui.on_cycle_channel_duration_filter(move || {
            let Some(ui) = weak.upgrade() else { return };
            let next = {
                let mut filter = channel_duration_filter
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *filter = (*filter + 1) % 4;
                *filter
            };
            ui.set_channel_duration_filter(next as i32);
            let sort_mode = *channel_sort_mode
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            apply_channel_filter_and_refresh(
                &ui,
                &weak,
                &channel_items_cache,
                &channel_generation,
                next,
                sort_mode,
            );
        });
    }
}

/// Category selection and paging for the channel grid.
/// Channel-category fetch on a worker thread: resolver call, paging cursor
/// update and the card refresh. The bundle is destructured back into the plain
/// names the body uses.
pub(super) fn run_channel_category_worker(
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
        for category in &categories {
            ids.insert(category.title.clone(), category.id.clone());
        }
        drop(ids);

        let visible_categories: Vec<_> = categories
            .into_iter()
            .filter(|category| !hidden.iter().any(|id| id == &category.id))
            .collect();

        let mut items = Vec::new();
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

            for item in cat_videos {
                if seen_ids.insert(item.id.clone()) {
                    items.push(item);
                }
            }

            // Incremental update to UI as each channel finishes
            let partial_display = filter_sort_channel_items(
                filter_catalog_items(items.clone(), &local_store),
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

        let filtered = filter_catalog_items(items, &local_store);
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
            if let Some(category) = categories
                .iter()
                .find(|category| category.title.eq_ignore_ascii_case(&cat_str))
            {
                effective_channel_id = category.id.clone();
            }
        }

        let mut items = Vec::new();
        let mut next_offset = None;
        let mut has_more = false;
        let mut error_kind = "";
        let mut error_message = None;

        match resolver.get_channel_history(&res_url, &effective_channel_id, 20, None) {
            Ok(history) => {
                next_offset = history.next_offset_id;
                has_more = history.has_more;
                items.extend(history.videos.into_iter().map(TvItem::from));
            }
            Err(history_error) => {
                match resolver.get_category_videos(
                    &res_url,
                    &effective_channel_id,
                    1,
                    "recent",
                    None,
                ) {
                    Ok(videos) => items.extend(videos.into_iter().map(TvItem::from)),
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

        let duration_filter = *channel_duration_filter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let sort_mode = *channel_sort_mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut empty_page_attempts = 0;
        loop {
            let visible = filter_sort_channel_items(
                filter_catalog_items(items.clone(), &local_store),
                "",
                duration_filter,
                sort_mode,
            );
            if !visible.is_empty() || !has_more || empty_page_attempts >= 3 {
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
                    items.extend(history.videos.into_iter().map(TvItem::from));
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
            if !items.is_empty() {
                channel_cache_map
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(
                        chan_id,
                        ChannelCacheEntry {
                            items: filter_catalog_items(items, &local_store),
                            next_offset,
                            has_more,
                        },
                    );
            }
            return;
        }

        let filtered = filter_catalog_items(items, &local_store);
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
        let error_message = if error_kind == "access-denied" {
            "Access to this channel was denied. Check the Resolver connection and try again."
                .to_owned()
        } else {
            error_details.clone()
        };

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

/// First population of the channel grid, run once while the handlers install.
pub(super) fn install_channel_initial_load(ui: &MainWindow, state: &ChannelHandlerState) {
    let local_store = state.local_store.clone();
    let credential_store = state.credential_store.clone();
    let resolver = state.resolver.clone();
    let cached_catalog = state.cached_catalog.clone();
    let channel_items_cache = state.channel_items_cache.clone();
    let category_ids = state.category_ids.clone();
    let channel_offset_id = state.channel_offset_id.clone();
    let channel_generation = state.channel_generation.clone();
    let channel_sort_mode = state.channel_sort_mode.clone();
    let channel_duration_filter = state.channel_duration_filter.clone();

    // Initial Channel Population
    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        let credential_store = credential_store.clone();
        let resolver = resolver.clone();
        let cached_catalog = cached_catalog.clone();
        let channel_items_cache = channel_items_cache.clone();
        let category_ids = category_ids.clone();
        let channel_offset_id = channel_offset_id.clone();
        let channel_generation = channel_generation.clone();
        let channel_sort_mode = channel_sort_mode.clone();
        let channel_duration_filter = channel_duration_filter.clone();
        let request_id = channel_generation.load(Ordering::SeqCst);

        std::thread::spawn(move || {
            let res_url = local_store
                .get_setting("resolver_base_url")
                .ok()
                .flatten()
                .or_else(|| credential_store.get().ok().flatten().map(|s| s.server_url))
                .unwrap_or_default();

            let hidden = local_store.get_hidden_channels().unwrap_or_default();
            let mut cat_names = vec!["All Channels".to_string()];
            let mut ids = HashMap::new();
            let mut initial_items = Vec::new();
            let mut next_offset = None;
            let mut has_more = false;
            let mut error_kind = String::new();
            let mut error_details = String::new();
            if res_url.is_empty() {
                error_kind = "connection".into();
                error_details = "Resolver URL is not configured.".into();
            } else {
                match resolver.get_categories(&res_url) {
                    Ok(cats) => {
                        for category in cats {
                            ids.insert(category.title.clone(), category.id.clone());
                            if !hidden.iter().any(|id| id == &category.id) {
                                cat_names.push(category.title);
                            }
                        }
                    }
                    Err(error) => {
                        error_kind = resolver_error_kind(&error).into();
                        error_details = format!(
                            "Could not load channel categories: {}",
                            resolver_error_summary(&error)
                        );
                    }
                }
                match resolver.get_channel_history(&res_url, "main", 20, None) {
                    Ok(history) => {
                        next_offset = history.next_offset_id;
                        has_more = history.has_more;
                        initial_items = history.videos.into_iter().map(TvItem::from).collect();
                    }
                    Err(error) => {
                        error_kind = resolver_error_kind(&error).into();
                        error_details = format!(
                            "Could not load channel history: {}",
                            resolver_error_summary(&error)
                        );
                    }
                }
            }
            let error_message = if error_kind == "access-denied" {
                "The Resolver denied access. Check the account and permissions configured for this channel.".to_owned()
            } else if !error_kind.is_empty() {
                "Channel data could not be loaded. Check the Resolver connection and retry."
                    .to_owned()
            } else {
                String::new()
            };
            initial_items = filter_catalog_items(initial_items, &local_store);
            *category_ids
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = ids;
            let weak_categories = weak.clone();
            slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak_categories.upgrade() {
                    let model = Rc::new(slint::VecModel::from(
                        cat_names
                            .into_iter()
                            .map(slint::SharedString::from)
                            .collect::<Vec<_>>(),
                    ));
                    ui.set_channels_categories(model.into());
                }
            })
            .ok();
            if channel_generation.load(Ordering::SeqCst) != request_id {
                return;
            }
            *channel_offset_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = next_offset;
            *channel_items_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = initial_items.clone();
            {
                let mut catalog = cached_catalog
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for item in &initial_items {
                    if !catalog.iter().any(|existing| existing.id == item.id) {
                        catalog.push(item.clone());
                    }
                }
            }
            let display_items = filter_sort_channel_items(
                initial_items,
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
            slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else { return };
                if channel_generation.load(Ordering::SeqCst) != request_id {
                    return;
                }
                let cards = display_items
                    .iter()
                    .map(tv_item_to_card)
                    .collect::<Vec<_>>();
                set_channel_catalog(&ui, cards.clone());
                ui.set_channel_has_more(has_more);
                ui.set_channel_loading(false);
                ui.set_channel_error_kind(error_kind.into());
                ui.set_channel_error_message(error_message.into());
                ui.set_channel_error_details(error_details.into());
                refresh_channel_thumbnails_async(
                    ui.as_weak(),
                    cards,
                    refresh_items,
                    refresh_generation,
                    request_id,
                );
            })
            .ok();
        });
    }
}
