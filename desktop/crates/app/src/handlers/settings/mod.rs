use crate::MainWindow;
use crate::catalog::set_catalog;
use crate::context::AppContext;
use slint::ComponentHandle;
use std::rc::Rc;

mod connection;
mod playback;
mod system;

use connection::install_settings_resolver_handlers;
use playback::{install_settings_playback_handlers, install_settings_resource_handlers};
use system::{install_settings_config_handlers, install_settings_system_handlers};

fn refresh_content_after_filter_change(ui: &MainWindow) {
    match ui.get_last_content_screen().as_str() {
        "home" => ui.invoke_refresh_home(),
        "browse" if !ui.get_is_catalog_search_results() => {
            ui.invoke_filter_category(ui.get_active_category());
        }
        "browse" => ui.invoke_search_catalog(ui.get_search_query()),
        "channels" => {
            let cat = ui.get_active_channel_category();
            if !cat.is_empty() {
                ui.invoke_select_channel_category(cat);
            } else {
                ui.invoke_refresh_channel_categories();
            }
        }
        _ => {}
    }
}

pub fn install_stage4_handlers(ui: &MainWindow, ctx: &AppContext) {
    install_settings_system_handlers(ui, ctx);
    install_settings_history_handlers(ui, ctx);
    install_settings_resolver_handlers(ui, ctx);
    install_settings_playback_handlers(ui, ctx);
    install_settings_resource_handlers(ui, ctx);
    install_settings_channel_visibility_handlers(ui, ctx);
    install_settings_config_handlers(ui, ctx);
}

/// The three "clear history" resets.
fn install_settings_history_handlers(ui: &MainWindow, ctx: &AppContext) {
    let local_store = ctx.local_store.clone();
    let cached_catalog = ctx.catalog.cached_catalog.clone();

    // Clear Search History
    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        ui.on_clear_search_history(move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_active_screen() == "settings" {
                let _ = local_store.clear_search_history();
                ui.set_recent_searches(
                    Rc::new(slint::VecModel::from(Vec::<slint::SharedString>::new())).into(),
                );
                ui.set_status("All search history cleared".into());
            } else {
                let label = super::browsing::search_context_label(
                    ui.get_active_screen().as_str(),
                    ui.get_active_category().as_str(),
                    ui.get_catalog_category_drilldown(),
                    ui.get_catalog_genre_query().as_str(),
                );
                let ctx = super::browsing::active_search_context(&ui);
                let _ = local_store.clear_search_history_context(&ctx);
                super::browsing::refresh_recent_searches_for_context(&ui, &local_store);
                ui.set_status(format!("Search history cleared for {label}").into());
            }
            ui.set_status_color(slint::Color::from_rgb_u8(140, 200, 160));
        });
    }

    // 3. Clear Resume Progress
    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        ui.on_clear_progress_history(move || {
            let Some(ui) = weak.upgrade() else { return };
            let _ = local_store.clear_all_progress();
            ui.set_status("Resume progress cleared".into());
            ui.set_status_color(slint::Color::from_rgb_u8(140, 200, 160));
            // Telegram resume data is local. Refresh the previous screen so
            // server-backed resume items remain visible and local Telegram
            // positions disappear from shelves and channel cards.
            refresh_content_after_filter_change(&ui);
        });
    }

    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        let cached_catalog = cached_catalog.clone();
        ui.on_clear_watch_history(move || {
            let Some(ui) = weak.upgrade() else { return };
            if let Err(error) = local_store.clear_played_history() {
                ui.set_status(format!("Could not clear watch history: {error}").into());
                ui.set_status_color(slint::Color::from_rgb_u8(244, 67, 54));
                return;
            }
            ui.set_status("Watch history cleared".into());
            ui.set_status_color(slint::Color::from_rgb_u8(140, 200, 160));
            if ui.get_last_content_screen() == "home" {
                ui.invoke_refresh_home();
            } else if ui.get_active_category() == "Watch History" {
                set_catalog(&ui, Vec::new());
                cached_catalog
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clear();
            }
        });
    }
}

/// Hidden-channel recovery and the image cache.
fn install_settings_channel_visibility_handlers(ui: &MainWindow, ctx: &AppContext) {
    let local_store = ctx.local_store.clone();

    // Unhide channels
    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        ui.on_unhide_channel(move |channel_id| {
            let Some(ui) = weak.upgrade() else { return };
            if let Err(error) = local_store.unhide_channel(&channel_id) {
                ui.set_status(format!("Could not unhide channel: {error}").into());
                ui.set_status_color(slint::Color::from_rgb_u8(244, 67, 54));
                return;
            }
            let channels = local_store.get_hidden_channels().unwrap_or_default();
            ui.set_hidden_channels_list(
                Rc::new(slint::VecModel::from(
                    channels
                        .into_iter()
                        .map(slint::SharedString::from)
                        .collect::<Vec<_>>(),
                ))
                .into(),
            );
            ui.invoke_refresh_channel_categories();
            ui.set_status("Channel unhidden".into());
            ui.set_status_color(slint::Color::from_rgb_u8(140, 200, 160));
        });
    }

    // 12. Unhide All Channels
    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        ui.on_unhide_all_channels(move || {
            let Some(ui) = weak.upgrade() else { return };
            let _ = local_store.clear_hidden_channels();
            let model = Rc::new(slint::VecModel::from(Vec::<slint::SharedString>::new()));
            ui.set_hidden_channels_list(model.into());
            ui.invoke_refresh_channel_categories();
            ui.set_status("All channels unhidden".into());
            ui.set_status_color(slint::Color::from_rgb_u8(140, 200, 160));
        });
    }

    // 12. Clear Image Cache
    {
        let weak = ui.as_weak();
        ui.on_clear_image_cache(move || {
            let Some(ui) = weak.upgrade() else { return };
            crate::thumbnails::clear_cache();
            match ui.get_last_content_screen().as_str() {
                "browse" => {
                    if ui.get_is_catalog_search_results() {
                        ui.invoke_search_catalog(ui.get_search_applied_query());
                    } else {
                        ui.invoke_filter_category(ui.get_active_category());
                    }
                }
                "channels" => {
                    let cat = ui.get_active_channel_category();
                    if !cat.is_empty() {
                        ui.invoke_select_channel_category(cat);
                    } else {
                        ui.invoke_refresh_channel_categories();
                    }
                }
                _ => ui.invoke_refresh_home(),
            }
            ui.set_status("Image cache cleared; reloading artwork…".into());
            ui.set_status_color(slint::Color::from_rgb_u8(140, 200, 160));
        });
    }
}
