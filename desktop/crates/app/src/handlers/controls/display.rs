//! Aspect ratio and HUD toggles.

use crate::MainWindow;
use crate::context::AppContext;
use crate::playback::show_error;
use slint::ComponentHandle;
use std::cell::Cell;
use std::rc::Rc;

use super::ASPECTS;

/// Aspect ratio, HUD and mute.
pub(super) fn install_display_handlers(ui: &MainWindow, ctx: &AppContext) {
    let player = ctx.player.clone();

    {
        let weak = ui.as_weak();
        let player = player.clone();
        let index = Rc::new(Cell::new(0usize));
        ui.on_cycle_aspect(move || {
            let Some(ui) = weak.upgrade() else { return };
            let Some(player) = &player else { return };
            let next = (index.get() + 1) % ASPECTS.len();
            index.set(next);
            let (aspect, label) = ASPECTS[next];
            if let Err(error) = player.set_aspect_override(aspect) {
                show_error(&ui, error.to_string());
                return;
            }
            ui.set_aspect_label(format!("Aspect: {label}").into());
        });
    }

    {
        let weak = ui.as_weak();
        let player = player.clone();
        ui.on_toggle_hud(move || {
            let Some(ui) = weak.upgrade() else { return };
            if !ui.get_player_media_loaded() {
                return;
            }
            let visible = !ui.get_hud_visible();
            ui.set_hud_visible(visible);
            if visible {
                if let Some(player) = &player {
                    ui.set_hud_text(crate::playback::stats_text(&player.stats()).into());
                } else {
                    ui.set_hud_text("Playback statistics unavailable".into());
                }
            } else {
                ui.set_hud_text("".into());
            }
        });
    }

    {
        let weak = ui.as_weak();
        let player = player.clone();
        ui.on_toggle_mute(move || {
            let Some(ui) = weak.upgrade() else { return };
            let Some(player) = &player else { return };
            let was_muted = ui.get_muted() || player.is_muted();
            let new_muted = !was_muted;
            if new_muted {
                let _ = player.set_muted(true);
                ui.set_muted(true);
            } else {
                let _ = player.set_muted(false);
                ui.set_muted(false);
                if ui.get_volume() <= 0.0 {
                    ui.set_volume(50.0);
                    let _ = player.set_volume(50.0);
                }
            }
        });
    }
}
