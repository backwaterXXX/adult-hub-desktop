//! Playback and resource preferences: seek step, cache limit, buffer profile,
//! low-RAM and pHash toggles. Shared types stay in `super`.
use super::*;

/// Seek step, build id and thumbnail-cache limits.
pub(super) fn install_settings_playback_handlers(ui: &MainWindow, ctx: &AppContext) {
    let local_store = ctx.local_store.clone();

    // Cycle Seek Step (10s, 15s, 30s)
    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        ui.on_cycle_seek_step(move || {
            let Some(ui) = weak.upgrade() else { return };
            let next = match ui.get_seek_step_sec() {
                5 => 10,
                10 => 15,
                15 => 30,
                _ => 5,
            };
            apply_seek_step(&ui, &local_store, next);
        });
    }

    // 6b. Explicit Seek Step Selection (5s, 10s, 15s, 30s)
    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        ui.on_select_seek_step(move |step| {
            let Some(ui) = weak.upgrade() else { return };
            apply_seek_step(&ui, &local_store, step.clamp(5, 60));
        });
    }

    // 6c. Copy Build ID to clipboard
    {
        let weak = ui.as_weak();
        ui.on_copy_build_id(move |build_id| {
            let Some(ui) = weak.upgrade() else { return };
            match crate::copy_text_to_clipboard(build_id.as_str()) {
                Ok(()) => {
                    ui.set_toast_message("Build ID copied to clipboard".into());
                    ui.set_toast_type("info".into());
                    ui.set_toast_action_text("".into());
                    ui.set_toast_visible(true);
                }
                Err(err) => {
                    log::warn!("Failed to copy build ID: {err}");
                    ui.set_status("Failed to copy build ID to clipboard".into());
                }
            }
        });
    }

    // 7. Cycle the persistent thumbnail cache size
    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        ui.on_cycle_cache_limit(move || {
            let Some(ui) = weak.upgrade() else { return };
            let current = local_store
                .get_setting("cache_limit_mb")
                .ok()
                .flatten()
                .and_then(|s| s.parse::<i32>().ok())
                .unwrap_or(1024);
            let next = match current {
                0 => 1024,
                1024 => 2048,
                2048 => 5120,
                5120 => 10240,
                10240 => 20480,
                20480 => 0,
                _ => 1024,
            };
            apply_cache_limit(&ui, &local_store, next);
        });
    }

    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        ui.on_set_cache_limit_mb(move |mb| {
            let Some(ui) = weak.upgrade() else { return };
            apply_cache_limit(&ui, &local_store, mb.max(0));
        });
    }

    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        ui.on_refresh_cache_size(move || {
            let Some(ui) = weak.upgrade() else { return };
            let current = local_store
                .get_setting("cache_limit_mb")
                .ok()
                .flatten()
                .and_then(|s| s.parse::<i32>().ok())
                .unwrap_or(1024);
            let limit_str = crate::thumbnails::format_cache_limit(current);
            let ui_weak = ui.as_weak();
            std::thread::spawn(move || {
                let used_bytes = crate::thumbnails::current_cache_size_bytes();
                let used_str = crate::thumbnails::format_cache_bytes(used_bytes);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_cache_usage_text(
                            format!("Used: {used_str} / Limit: {limit_str}").into(),
                        );
                    }
                });
            });
        });
    }
}

/// Low-RAM mode, video matching and the excluded-tag list.
pub(super) fn install_settings_resource_handlers(ui: &MainWindow, ctx: &AppContext) {
    let local_store = ctx.local_store.clone();

    // Toggle Low-RAM Mode
    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        ui.on_toggle_low_ram(move || {
            let Some(ui) = weak.upgrade() else { return };
            let active = !ui.get_low_ram_active();
            let _ = local_store.set_setting("low_ram_mode", if active { "true" } else { "false" });
            crate::thumbnails::set_low_ram_mode(active);
            // Cached posters may use the previous size; regenerate them with
            // the new decode target.
            crate::thumbnails::clear_cache();
            ui.set_low_ram_active(active);
            ui.set_status(
                if active {
                    "Low-RAM mode enabled"
                } else {
                    "Low-RAM mode disabled"
                }
                .into(),
            );
            ui.set_status_color(slint::Color::from_rgb_u8(140, 200, 160));
            // Settings is the active screen while this toggle is clicked. Refresh the
            // content screen the user came from so regenerated URLs use the new size.
            refresh_content_after_filter_change(&ui);
        });
    }

    // 9. Toggle Video Matching (pHash)
    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        ui.on_toggle_phash(move || {
            let Some(ui) = weak.upgrade() else { return };
            let active = !ui.get_phash_active();
            let _ =
                local_store.set_setting("phash_on_playback", if active { "true" } else { "false" });
            ui.set_phash_active(active);
            ui.set_status(
                if active {
                    "Video matching (pHash) enabled"
                } else {
                    "Video matching disabled"
                }
                .into(),
            );
            ui.set_status_color(slint::Color::from_rgb_u8(140, 200, 160));
        });
    }

    // 10. Excluded Tags
    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        ui.on_add_excluded_tag(move |tag| {
            let Some(ui) = weak.upgrade() else { return };
            let tag = tag.trim().to_string();
            if !tag.is_empty() {
                let _ = local_store.exclude_tag(&tag);
                if let Ok(tags) = local_store.get_excluded_tags() {
                    let model = Rc::new(slint::VecModel::from(
                        tags.into_iter()
                            .map(slint::SharedString::from)
                            .collect::<Vec<_>>(),
                    ));
                    ui.set_excluded_tags_list(model.into());
                }
                ui.set_new_tag_input("".into());
                refresh_content_after_filter_change(&ui);
            }
        });
    }

    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        ui.on_remove_excluded_tag(move |tag| {
            let Some(ui) = weak.upgrade() else { return };
            let _ = local_store.remove_excluded_tag(&tag);
            if let Ok(tags) = local_store.get_excluded_tags() {
                let model = Rc::new(slint::VecModel::from(
                    tags.into_iter()
                        .map(slint::SharedString::from)
                        .collect::<Vec<_>>(),
                ));
                ui.set_excluded_tags_list(model.into());
            }
            refresh_content_after_filter_change(&ui);
        });
    }
}

fn apply_seek_step(ui: &MainWindow, local_store: &adult_hub_storage::LocalStore, step: i32) {
    let _ = local_store.set_setting("seek_step_sec", &step.to_string());
    ui.set_seek_step_sec(step);
    ui.set_seek_step_label(format!("Step: {step}s").into());
}

fn apply_cache_limit(ui: &MainWindow, local_store: &adult_hub_storage::LocalStore, mb: i32) {
    let _ = local_store.set_setting("cache_limit_mb", &mb.to_string());
    crate::thumbnails::set_cache_limit_mb_async(mb as usize);
    let limit_str = crate::thumbnails::format_cache_limit(mb);
    ui.set_cache_limit_label(format!("Cache Limit: {limit_str}").into());
    ui.set_cache_limit_mb(mb);
    let ui_weak = ui.as_weak();
    std::thread::spawn(move || {
        let used_bytes = crate::thumbnails::current_cache_size_bytes();
        let used_str = crate::thumbnails::format_cache_bytes(used_bytes);
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_cache_usage_text(format!("Used: {used_str} / Limit: {limit_str}").into());
            }
        });
    });
}
