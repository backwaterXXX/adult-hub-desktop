//! Sidebar, channel switching and sort/filter installers.

use super::super::pagination::apply_channel_filter_and_refresh;
use super::super::*;
use super::predicates;
use crate::MainWindow;
use crate::catalog::set_channel_catalog;
use slint::ComponentHandle;
use std::rc::Rc;

/// Loads the resolver category list for the sidebar.
pub(crate) fn install_channel_category_handlers(ui: &MainWindow, state: &ChannelHandlerState) {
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
                let ids = predicates::category_id_index(&categories);
                let mut names = vec!["All Channels".to_string()];
                names.extend(predicates::visible_category_titles(&categories, &hidden));
                *category_ids.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = ids;
                let names_clone = names.clone();
                let local_store_clone = local_store.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        let model = names_clone
                            .iter()
                            .map(|name| slint::SharedString::from(name.as_str()))
                            .collect::<Vec<_>>();
                        ui.set_channels_categories(Rc::new(slint::VecModel::from(model)).into());
                        if ui.get_channel_error_kind() == "categories" {
                            ui.set_channel_error_kind("".into());
                            ui.set_channel_error_message("".into());
                            ui.set_channel_error_details("".into());
                        }

                        // Restore saved single channel if known and not already selected
                        let active = ui.get_active_channel_category().to_string();
                        if active.is_empty() {
                            if let Ok(Some(saved)) = local_store_clone.get_selected_channel() {
                                if predicates::saved_channel_is_available(&names_clone, &saved) {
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
pub(crate) fn install_channel_switch_handler(ui: &MainWindow, state: &ChannelHandlerState) {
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
pub(crate) fn install_channel_sort_handlers(ui: &MainWindow, state: &ChannelHandlerState) {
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
