//! First population of the channel grid.

use super::super::search::filter_sort_channel_items;
use super::super::*;
use super::predicates;
use crate::MainWindow;
use crate::catalog::{
    filter_catalog_items, refresh_channel_thumbnails_async, set_channel_catalog, tv_item_to_card,
};
use adult_hub_client::TvItem;
use slint::ComponentHandle;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::Ordering;

/// First population of the channel grid, run once while the handlers install.
pub(crate) fn install_channel_initial_load(ui: &MainWindow, state: &ChannelHandlerState) {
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
                        ids = predicates::category_id_index(&cats);
                        cat_names.extend(predicates::visible_category_titles(&cats, &hidden));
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
            let error_message = predicates::initial_channel_error_message(&error_kind);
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
