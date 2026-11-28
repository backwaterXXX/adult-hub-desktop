//! System info, config import/export, the redacted diagnostics bundle and the
//! log helpers. Shared types stay in `super`.
use super::*;

use adult_hub_client::{ServiceUrlPolicy, ServiceUrlValidation};
use std::sync::atomic::Ordering;

use crate::playback::{export_file_dialog, pick_config_file, show_error};

/// System information, the shared confirm dialog and the emergency exit.
pub(super) fn install_settings_system_handlers(ui: &MainWindow, ctx: &AppContext) {
    let player = ctx.player.clone();
    let session_ctrl = ctx.session_ctrl.clone();
    let current_item = ctx.playback.current_playing_item.clone();

    {
        let weak = ui.as_weak();
        let player = player.clone();
        ui.on_refresh_system_info(move || {
            if let Some(ui) = weak.upgrade() {
                crate::system_info::update_ui(&ui, player.as_deref());
                ui.set_status("System information refreshed".into());
                ui.set_status_color(slint::Color::from_rgb_u8(140, 200, 160));
            }
        });
    }

    {
        let weak = ui.as_weak();
        ui.on_confirm_dialog_accepted(move |action| {
            let Some(ui) = weak.upgrade() else { return };
            match action.as_str() {
                "search" => ui.invoke_clear_search_history(),
                "watch" => ui.invoke_clear_watch_history(),
                "progress" => ui.invoke_clear_progress_history(),
                "cache" => ui.invoke_clear_image_cache(),
                _ => {}
            }
        });
    }

    // 1. Emergency Panic Exit (Immediately hide, mute/stop, checkpoint, exit)
    {
        let weak = ui.as_weak();
        let player = player.clone();
        let session_ctrl = session_ctrl.clone();
        let current_item = current_item.clone();
        ui.on_panic_exit(move || {
            crate::diagnostics::GLOBAL_LOG.w(
                "Privacy",
                "Panic exit triggered; terminating process immediately",
            );
            if let Some(ui) = weak.upgrade() {
                let _ = ui.window().hide();
            }
            if let Some(player) = &player {
                let pos_ms = (player.position().unwrap_or(0.0) * 1000.0).max(0.0) as u64;
                let dur_ms = (player.duration().unwrap_or(0.0) * 1000.0).max(0.0) as u64;
                let _ = player.set_muted(true);
                if let Some(item) = current_item
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .as_ref()
                {
                    session_ctrl.checkpoint_progress(item, pos_ms, dur_ms, false);
                }
                let _ = player.stop();
            }
            std::process::exit(0);
        });
    }
}

/// Configuration import/export and the redacted diagnostics bundle.
pub(super) fn install_settings_config_handlers(ui: &MainWindow, ctx: &AppContext) {
    let local_store = ctx.local_store.clone();
    let credential_store = ctx.credential_store.clone();
    let phash_coord = ctx.phash_coord.clone();
    let player = ctx.player.clone();
    let autoplay_active = ctx.playback.autoplay_active.clone();

    // Export Configuration
    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        ui.on_export_config(move || {
            let Some(ui) = weak.upgrade() else { return };
            export_config_to_file(&ui, &local_store);
        });
    }

    // 14. Import Configuration
    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        let credential_store = credential_store.clone();
        let phash_coord = phash_coord.clone();
        let autoplay_active = autoplay_active.clone();
        ui.on_import_config(move || {
            let Some(ui) = weak.upgrade() else { return };
            import_config_from_file(
                &ui,
                &local_store,
                &credential_store,
                &phash_coord,
                &autoplay_active,
            );
        });
    }

    // 15. Export Redacted Diagnostics
    {
        let weak = ui.as_weak();
        let player = player.clone();
        ui.on_export_diagnostics(move || {
            let Some(ui) = weak.upgrade() else { return };
            export_redacted_diagnostics(&ui, player.as_deref());
        });
    }

    // 15a. Show the redacted startup log tail in Settings, so a support report
    // can quote it without leaving the app.
    {
        let weak = ui.as_weak();
        ui.on_show_startup_log(move || {
            let Some(ui) = weak.upgrade() else { return };
            show_startup_log_tail(&ui);
        });
    }

    // 15b. Open the folder holding startup.log and store.db.
    {
        let weak = ui.as_weak();
        ui.on_open_logs_folder(move || {
            let Some(ui) = weak.upgrade() else { return };
            open_logs_folder(&ui);
        });
    }
}

/// Writes the non-secret configuration to the file the user picks.
fn export_config_to_file(ui: &MainWindow, local_store: &adult_hub_storage::LocalStore) {
    match local_store.export_non_secret_config_json() {
        Ok(json) => {
            let target_path = export_file_dialog("adult-hub-config.json", "json");
            match std::fs::write(&target_path, json) {
                Ok(_) => {
                    crate::diagnostics::GLOBAL_LOG
                        .i("Config", &format!("Config exported to {target_path}"));
                    ui.set_status(format!("Config exported to {target_path}").into());
                    ui.set_status_color(slint::Color::from_rgb_u8(140, 200, 160));
                }
                Err(e) => show_error(ui, format!("Failed to write config: {e}")),
            }
        }
        Err(e) => show_error(ui, format!("Export error: {e}")),
    }
}

/// Applies a config file the user picks, then re-checks the resolver it carries.
fn import_config_from_file(
    ui: &MainWindow,
    local_store: &adult_hub_storage::LocalStore,
    credential_store: &adult_hub_storage::CredentialStore,
    phash_coord: &crate::phash::PhashCoordinator,
    autoplay_active: &std::sync::atomic::AtomicBool,
) {
    let import_path = pick_config_file();
    let Some(json) = import_path.and_then(|p| std::fs::read_to_string(&p).ok()) else {
        show_error(ui, "Nie wybrano pliku konfiguracji");
        return;
    };

    match local_store.import_non_secret_config_json(&json) {
        Ok(()) => {
            crate::diagnostics::GLOBAL_LOG.i("Config", "Config imported successfully");
            if let Ok(config) = local_store.export_non_secret_config() {
                apply_imported_config(ui, autoplay_active, &config);
            }
            ui.set_status("Configuration imported successfully".into());
            ui.set_status_color(slint::Color::from_rgb_u8(140, 200, 160));
            revalidate_imported_resolver_url(ui, local_store, credential_store, phash_coord);
            refresh_resolver_thumbnail_auth(local_store, credential_store);
        }
        Err(err) => show_error(ui, format!("Odrzucono import konfiguracji: {err}")),
    }
}

/// Pushes the imported values into the settings controls.
fn apply_imported_config(
    ui: &MainWindow,
    autoplay_active: &std::sync::atomic::AtomicBool,
    config: &adult_hub_storage::AppConfigExport,
) {
    crate::thumbnails::set_cache_limit_mb_async(config.cache_limit_mb.max(0) as usize);
    ui.set_seek_step_sec(config.seek_step_sec);
    ui.set_seek_step_label(format!("Step: {}s", config.seek_step_sec).into());
    ui.set_cache_limit_label(
        format!(
            "Cache Limit: {}",
            crate::thumbnails::format_cache_limit(config.cache_limit_mb)
        )
        .into(),
    );
    ui.set_phash_active(config.phash_on_playback);
    autoplay_active.store(config.autoplay_next, Ordering::SeqCst);
    ui.set_autoplay_active(config.autoplay_next);
    crate::thumbnails::set_low_ram_mode(config.low_ram_mode);
    ui.set_low_ram_active(config.low_ram_mode);
    if let Some(url) = config.resolver_base_url.clone() {
        ui.set_resolver_url_input(url.into());
    }
    if let Some(lib_name) = config.selected_library_name.clone() {
        ui.set_current_library(lib_name.into());
    }
    let tags_model = Rc::new(slint::VecModel::from(
        config
            .excluded_tags
            .iter()
            .cloned()
            .map(slint::SharedString::from)
            .collect::<Vec<_>>(),
    ));
    ui.set_excluded_tags_list(tags_model.into());
    let channels_model = Rc::new(slint::VecModel::from(
        config
            .hidden_channel_ids
            .iter()
            .cloned()
            .map(slint::SharedString::from)
            .collect::<Vec<_>>(),
    ));
    ui.set_hidden_channels_list(channels_model.into());
}

/// Drops an imported resolver URL that is cleartext-without-consent or invalid.
fn revalidate_imported_resolver_url(
    ui: &MainWindow,
    local_store: &adult_hub_storage::LocalStore,
    credential_store: &adult_hub_storage::CredentialStore,
    phash_coord: &crate::phash::PhashCoordinator,
) {
    let imported_resolver_url = local_store
        .get_setting("resolver_base_url")
        .ok()
        .flatten()
        .unwrap_or_default();
    if !imported_resolver_url.is_empty() {
        match ServiceUrlPolicy::inspect(&imported_resolver_url, false) {
            ServiceUrlValidation::Valid(service_url)
                if service_url.uses_cleartext
                    && !super::super::request_cleartext_consent(
                        ui,
                        local_store,
                        &service_url.normalized,
                        "resolver-save",
                    ) =>
            {
                let _ = local_store.set_setting("resolver_base_url", "");
                let _ = local_store.set_setting("resolver_url", "");
                ui.set_resolver_url_input(service_url.normalized.into());
                let session = credential_store.get().ok().flatten();
                phash_coord.update_auth(
                    "",
                    session
                        .as_ref()
                        .map(|session| session.access_token.as_str()),
                );
            }
            ServiceUrlValidation::Invalid(error) => {
                let _ = local_store.set_setting("resolver_base_url", "");
                let _ = local_store.set_setting("resolver_url", "");
                ui.set_resolver_url_input("".into());
                show_error(ui, format!("Importowany adres serwera odrzucony: {error}"));
            }
            _ => {}
        }
    }
}

/// Points the thumbnail cache at the resolver the import left behind.
fn refresh_resolver_thumbnail_auth(
    local_store: &adult_hub_storage::LocalStore,
    credential_store: &adult_hub_storage::CredentialStore,
) {
    let active_resolver_url = local_store
        .get_setting("resolver_base_url")
        .ok()
        .flatten()
        .filter(|url| !url.is_empty())
        .or_else(|| {
            credential_store
                .get()
                .ok()
                .flatten()
                .map(|session| session.server_url)
        })
        .unwrap_or_default();
    crate::thumbnails::set_resolver_base_url(&active_resolver_url);
    let active_token = credential_store
        .get()
        .ok()
        .flatten()
        .map(|session| session.access_token);
    crate::thumbnails::set_resolver_auth_token(active_token.as_deref());
}

/// Writes the redacted diagnostics bundle the user asks for.
fn export_redacted_diagnostics(ui: &MainWindow, player: Option<&adult_hub_player::Player>) {
    let target_path = export_file_dialog("adult-hub-diagnostics.txt", "txt");
    let info = crate::system_info::snapshot();
    let os = format!("{} {}", info.os_name, info.os_version);
    let processors = info.logical_processors.to_string();
    let total_memory = format!("{} MB", info.total_memory_mb);
    let available_memory = format!("{} MB", info.available_memory_mb);
    let vulkan_loader = info.vulkan_loader.clone();
    let decoder_support =
        match player.and_then(adult_hub_player::Player::common_video_decoder_support) {
            Some(support) => format!(
                "H.264={}, HEVC={}, VP9={}, AV1={}",
                support[0], support[1], support[2], support[3]
            ),
            None => "Unavailable".to_owned(),
        };
    let extra = [
        ("OS", os.as_str()),
        ("Processor", info.cpu_brand.as_str()),
        ("Logical processors", processors.as_str()),
        ("Total RAM", total_memory.as_str()),
        ("Available RAM", available_memory.as_str()),
        ("Vulkan loader", vulkan_loader.as_str()),
        ("libmpv decoder support", decoder_support.as_str()),
    ];
    let mut text = crate::diagnostics::GLOBAL_LOG.export_text(env!("CARGO_PKG_VERSION"), &extra);
    text.push_str("\n--- Startup log tail (redacted) ---\n");
    text.push_str(&crate::diagnostics::redacted_startup_log_tail(
        &crate::startup_log_path(),
        64 * 1024,
    ));
    let parent = std::path::Path::new(&target_path)
        .parent()
        .map(std::fs::create_dir_all);
    let result = match parent {
        Some(Err(e)) => Err(e),
        _ => std::fs::write(&target_path, text),
    };
    match result {
        Ok(()) => {
            ui.set_status(format!("Redacted diagnostics exported to {target_path}").into());
            ui.set_status_color(slint::Color::from_rgb_u8(140, 200, 160));
        }
        Err(e) => show_error(ui, format!("Diagnostics export failed: {e}")),
    }
}

/// Shows the redacted startup log tail inside Settings.
fn show_startup_log_tail(ui: &MainWindow) {
    let tail = crate::diagnostics::redacted_startup_log_tail(&crate::startup_log_path(), 64 * 1024);
    ui.set_startup_log_text(tail.into());
}

/// Opens the folder holding startup.log and store.db in the file manager.
fn open_logs_folder(ui: &MainWindow) {
    let dir = crate::startup_log_path()
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let opened = if cfg!(windows) {
        std::process::Command::new("explorer.exe")
            .arg(&dir)
            .spawn()
            .is_ok()
    } else {
        std::process::Command::new("xdg-open")
            .arg(&dir)
            .spawn()
            .is_ok()
    };
    if opened {
        crate::log_debug(&format!("logs folder opened: {dir}"));
        ui.set_status(format!("Logs folder opened: {dir}").into());
        ui.set_status_color(slint::Color::from_rgb_u8(140, 200, 160));
    } else {
        show_error(ui, format!("Could not open the logs folder. Path: {dir}"));
    }
}
