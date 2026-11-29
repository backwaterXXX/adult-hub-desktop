//! The download panel and its per-item actions.

use crate::MainWindow;
use crate::context::AppContext;
use slint::ComponentHandle;

/// Download queue: start, pause, resume, cancel and reveal.
pub(super) fn install_download_handlers(ui: &MainWindow, ctx: &AppContext) {
    {
        let ui_weak = ui.as_weak();
        let ctx_dl = ctx.clone();
        ui.on_trigger_download(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let current_item = ctx_dl
                .playback
                .current_playing_item
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let Some(item) = current_item else {
                ui.set_toast_message("No active video to download".into());
                ui.set_toast_type("info".into());
                ui.set_toast_action_text("".into());
                ui.set_toast_visible(true);
                return;
            };

            if ctx_dl
                .download_manager
                .is_active_or_queued_for_item(&item.id)
            {
                ui.set_download_panel_open(!ui.get_download_panel_open());
                return;
            }

            let ext =
                crate::download::normalize_container_extension(item.container.as_deref(), None);
            let suggested_name = crate::download::build_suggested_filename(&item.title, ext);

            if let Some(target_path) =
                crate::download::prompt_save_file_destination(&suggested_name, ext)
            {
                // Download queues or starts in the background without automatically opening the panel.
                if !ctx_dl.download_manager.is_downloading() {
                    ui.set_download_status("preparing".into());
                    ui.set_download_title(item.title.clone().into());
                    ui.set_download_item_id(item.id.clone().into());
                    ui.set_download_indeterminate(true);
                    ui.set_download_progress(0.0);
                    ui.set_download_bytes_text("Preparing video stream…".into());
                    ui.set_download_speed_text("".into());
                }
                crate::download::start_item_download(
                    &ctx_dl,
                    &item,
                    target_path,
                    ctx_dl.download_manager.clone(),
                );
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        ui.on_toggle_download_panel(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            ui.set_download_panel_open(!ui.get_download_panel_open());
            ui.set_player_controls_visible(true);
        });
    }

    {
        let ui_weak = ui.as_weak();
        let ctx_dl = ctx.clone();
        ui.on_cancel_download(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            ctx_dl.download_manager.cancel_and_advance(&ctx_dl);
            ui.set_download_status("error".into());
            ui.set_download_error_text("Download cancelled".into());
        });
    }

    {
        let ctx_dl = ctx.clone();
        ui.on_pause_download(move || {
            ctx_dl.download_manager.pause();
        });
    }

    {
        let ctx_dl = ctx.clone();
        ui.on_resume_download(move || {
            ctx_dl.download_manager.resume(&ctx_dl);
        });
    }

    {
        let ctx_dl = ctx.clone();
        ui.on_cancel_queued_download(move |id| {
            ctx_dl.download_manager.cancel_queued(&id);
        });
    }

    {
        ui.on_open_download_file(move |path| {
            crate::download::open_file(std::path::Path::new(path.as_str()));
        });
    }

    {
        ui.on_open_download_folder_for_path(move |path| {
            crate::download::open_folder_in_explorer(std::path::Path::new(path.as_str()));
        });
    }

    {
        let ui_weak = ui.as_weak();
        let ctx_dl = ctx.clone();
        ui.on_retry_download(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let task = ctx_dl.download_manager.current_task();
            let Some(task) = task else { return };
            let item = ctx_dl.find_catalog_item(&task.item_id).or_else(|| {
                ctx_dl
                    .playback
                    .current_playing_item
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone()
            });
            let Some(item) = item else { return };

            ui.set_download_panel_open(true);
            ui.set_download_status("preparing".into());
            ui.set_download_title(item.title.clone().into());
            ui.set_download_item_id(item.id.clone().into());
            ui.set_download_indeterminate(true);
            ui.set_download_progress(0.0);
            ui.set_download_bytes_text("Preparing download…".into());
            let rendition = task.rendition_id.clone();
            crate::download::start_item_download_with_rendition(
                &ctx_dl,
                &item,
                task.target_path.clone(),
                ctx_dl.download_manager.clone(),
                rendition,
            );
        });
    }

    {
        let ui_weak = ui.as_weak();
        let ctx_dl = ctx.clone();
        ui.on_open_download_folder(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            if let Some(task) = ctx_dl.download_manager.current_task() {
                if let Ok(st) = task.status.lock() {
                    if let crate::download::DownloadStatus::Completed {
                        ref folder_path, ..
                    } = *st
                    {
                        crate::download::open_folder_in_explorer(folder_path);
                        return;
                    }
                }
                crate::download::open_folder_in_explorer(&task.target_path);
            } else {
                let file_path = ui.get_download_file_path();
                if !file_path.is_empty() {
                    crate::download::open_folder_in_explorer(std::path::Path::new(
                        file_path.as_str(),
                    ));
                }
            }
        });
    }
}
