//! Speed, buffer profile, hardware decoding, autoplay and quality.

use crate::MainWindow;
use crate::context::AppContext;
use crate::playback::show_error;
use adult_hub_player::BufferProfile;
use slint::ComponentHandle;
use std::sync::atomic::Ordering;

use super::queue::trigger_movie_switch;

pub fn apply_and_persist_buffer_profile(
    ui: &MainWindow,
    player: Option<&adult_hub_player::Player>,
    local_store: &adult_hub_storage::LocalStore,
    profile: BufferProfile,
) -> Result<(), String> {
    if let Some(player) = player {
        if let Err(e) = player.set_buffer_profile(profile) {
            return Err(format!("Failed to apply buffer profile: {e}"));
        }
    }
    if let Err(e) = local_store.set_setting("buffer_profile", profile.id()) {
        crate::diagnostics::GLOBAL_LOG.w(
            "Settings",
            &format!("Could not persist buffer profile: {e}"),
        );
    }
    ui.set_buffer_profile(profile.id().into());
    ui.set_buffer_profile_label(format!("Buffer: {}", profile.name()).into());
    ui.set_buffer_profile_description(profile.description().into());
    crate::diagnostics::GLOBAL_LOG.i(
        "Player",
        &format!(
            "Buffer profile active: {} (max_bytes={}, back_bytes={}, readahead={}s, wait={}s)",
            profile.name(),
            profile.demuxer_max_bytes(),
            profile.demuxer_max_back_bytes(),
            profile.demuxer_readahead_secs(),
            profile.cache_pause_wait()
        ),
    );
    Ok(())
}

/// Speed, buffer profile, hardware decoding, autoplay and the queue controls.
pub(super) fn install_playback_option_handlers(ui: &MainWindow, ctx: &AppContext) {
    let player = ctx.player.clone();
    let autoplay_active = ctx.playback.autoplay_active.clone();
    let hwdec_active = ctx.playback.hwdec_active.clone();
    let current_item = ctx.playback.current_playing_item.clone();
    let local_store = ctx.local_store.clone();

    {
        let weak = ui.as_weak();
        let player = player.clone();
        const SPEEDS: [f64; 4] = [1.0, 1.25, 1.5, 2.0];
        ui.on_cycle_speed(move || {
            let Some(ui) = weak.upgrade() else { return };
            let Some(player) = &player else { return };
            let current_speed = player.get_f64("speed").unwrap_or(1.0);
            let current_index = SPEEDS
                .iter()
                .position(|speed| (*speed - current_speed).abs() < 0.001)
                .unwrap_or(0);
            let next = (current_index + 1) % SPEEDS.len();
            let speed = SPEEDS[next];
            if let Err(error) = player.set_speed(speed) {
                show_error(&ui, error.to_string());
            } else {
                ui.set_speed_label(format!("{speed:.2}x").into());
            }
        });
    }

    {
        let weak = ui.as_weak();
        let player = player.clone();
        let local_store = local_store.clone();
        ui.on_select_buffer_profile(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(profile) = BufferProfile::from_id(&id) else {
                show_error(&ui, format!("Unknown buffer profile: {id}"));
                return;
            };
            if let Err(err) =
                apply_and_persist_buffer_profile(&ui, player.as_deref(), &local_store, profile)
            {
                show_error(&ui, err);
            }
        });
    }

    {
        let weak = ui.as_weak();
        let player = player.clone();
        let local_store = local_store.clone();
        ui.on_cycle_buffer_profile(move || {
            let Some(ui) = weak.upgrade() else { return };
            let current = player
                .as_ref()
                .map(|p| p.buffer_profile())
                .unwrap_or(BufferProfile::Standard);
            let current_idx = BufferProfile::ALL
                .iter()
                .position(|p| *p == current)
                .unwrap_or(0);
            let next_profile = BufferProfile::ALL[(current_idx + 1) % BufferProfile::ALL.len()];
            if let Err(err) =
                apply_and_persist_buffer_profile(&ui, player.as_deref(), &local_store, next_profile)
            {
                show_error(&ui, err);
            }
        });
    }

    {
        let weak = ui.as_weak();
        let player = player.clone();
        let hwdec_active = hwdec_active.clone();
        ui.on_toggle_hwdec(move || {
            let Some(ui) = weak.upgrade() else { return };
            let Some(player) = &player else { return };
            let active = !hwdec_active.load(Ordering::SeqCst);
            hwdec_active.store(active, Ordering::SeqCst);
            let mode = if active { "auto-safe" } else { "no" };
            if let Err(error) = player.set_hwdec(mode) {
                show_error(&ui, error.to_string());
            } else {
                ui.set_hwdec_active(active);
                ui.set_status(format!("Decoder mode: {mode}").into());
            }
        });
    }

    {
        let weak = ui.as_weak();
        let autoplay_active = autoplay_active.clone();
        let local_store = local_store.clone();
        ui.on_toggle_autoplay(move || {
            let Some(ui) = weak.upgrade() else { return };
            let active = !autoplay_active.load(Ordering::SeqCst);
            if let Err(error) =
                local_store.set_setting("autoplay_next", if active { "true" } else { "false" })
            {
                show_error(&ui, format!("Could not save autoplay setting: {error}"));
                return;
            }
            autoplay_active.store(active, Ordering::SeqCst);
            ui.set_autoplay_active(active);
            ui.set_status(if active {
                "Autoplay next enabled".into()
            } else {
                "Autoplay next disabled".into()
            });
        });
    }

    {
        let weak = ui.as_weak();
        let ctx_clone = ctx.clone();
        ui.on_play_random(move || {
            let Some(ui) = weak.upgrade() else { return };
            trigger_movie_switch(&ui, &ctx_clone, true);
        });
    }

    {
        let weak = ui.as_weak();
        let ctx_clone = ctx.clone();
        ui.on_play_next(move || {
            let Some(ui) = weak.upgrade() else { return };
            trigger_movie_switch(&ui, &ctx_clone, false);
        });
    }

    {
        let weak = ui.as_weak();
        let current_item = current_item.clone();
        let player = player.clone();
        let ctx_det = ctx.clone();
        ui.on_open_current_item_details(move || {
            let Some(ui) = weak.upgrade() else { return };
            let maybe_item = current_item
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if let Some(item) = maybe_item {
                let was_playing = ui.get_playing();
                ctx_det
                    .playback
                    .player_paused_for_details
                    .store(was_playing, std::sync::atomic::Ordering::SeqCst);
                if was_playing {
                    if let Some(p) = &player {
                        let _ = p.set_pause(true);
                    }
                    ui.set_playing(false);
                }
                ui.invoke_open_item_detail(item.id.into());
            }
        });
    }

    {
        let weak = ui.as_weak();
        let player = player.clone();
        let current_item = current_item.clone();
        ui.on_replay_current(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_playback_ended_visible(false);
            ui.set_autoplay_countdown_sec(0);
            if let Some(player) = &player {
                if ui.get_player_media_loaded() {
                    let _ = player.seek_absolute(0.0);
                    let _ = player.set_pause(false);
                    ui.set_playing(true);
                    return;
                }
            }
            let maybe_item = current_item
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if let Some(item) = maybe_item {
                ui.invoke_play_item(item.id.into());
            }
        });
    }

    {
        let weak = ui.as_weak();
        let player = player.clone();
        let current_item = current_item.clone();
        let ctx_start = ctx.clone();
        ui.on_play_current_from_start(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_playback_ended_visible(false);
            ui.set_autoplay_countdown_sec(0);
            if let Some(player) = &player {
                if ui.get_player_media_loaded() {
                    let _ = player.seek_absolute(0.0);
                    let _ = player.set_pause(false);
                    ui.set_player_state("playing".into());
                    ui.set_playing(true);
                    return;
                }
            }
            let maybe_item = current_item
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if let Some(item) = maybe_item {
                crate::playback::start_item_playback_with_resume_ctx(
                    &ui,
                    &ctx_start,
                    item,
                    Some(false),
                );
            }
        });
    }

    {
        let weak = ui.as_weak();
        let ctx_quality = ctx.clone();
        ui.on_select_quality(move |variant_id| {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_player_quality_panel_open(false);
            ui.set_player_quality_subpage_open(false);
            crate::playback::switch_video_quality(&ui, &ctx_quality, variant_id.to_string());
        });
    }
}
