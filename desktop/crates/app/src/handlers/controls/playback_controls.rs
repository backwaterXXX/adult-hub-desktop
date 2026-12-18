//! Play/pause, retry, seeking and volume.

use crate::MainWindow;
use crate::context::AppContext;
use crate::playback::show_error;
use slint::ComponentHandle;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

#[derive(Default)]
struct SeekRepeatState {
    direction: i32,
    base_step_seconds: i32,
    next_step_seconds: i32,
    last_seek_at: Option<Instant>,
}

fn compute_volume_state(vol: f32, muted: bool) -> (f32, bool) {
    let clamped = vol.clamp(0.0, 100.0);
    let new_muted = if clamped > 0.0 && muted { false } else { muted };
    (clamped, new_muted)
}

/// Records the position reached when the user pauses: the local checkpoint and
/// one immediate progress report, both for the item that is playing.
fn checkpoint_pause_position(ctx: &AppContext, player: &adult_hub_player::Player) {
    let Some(item) = ctx
        .playback
        .current_playing_item
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
    else {
        return;
    };
    let position_ms = (player.position().unwrap_or(0.0).max(0.0) * 1000.0) as u64;
    let duration_ms = (player.duration().unwrap_or(0.0).max(0.0) * 1000.0) as u64;
    if duration_ms == 0 {
        return;
    }
    let completed = crate::session::PlaybackSessionController::is_playback_completed(
        position_ms,
        duration_ms,
        false,
    );
    ctx.session_ctrl
        .checkpoint_progress(&item, position_ms, duration_ms, completed);
    ctx.reporter
        .report_progress_checkpoint(&item.id, position_ms, duration_ms, completed);
}

/// Play/pause, retry, seeking and volume.
pub(super) fn install_playback_transport_handlers(ui: &MainWindow, ctx: &AppContext) {
    let player = ctx.player.clone();
    let seek_repeat_state = Arc::new(Mutex::new(SeekRepeatState::default()));
    let seek_feedback_generation = Arc::new(AtomicU64::new(0));

    {
        let weak = ui.as_weak();
        let player = player.clone();
        let ctx_toggle = ctx.clone();
        ui.on_toggle_play(move || {
            let Some(ui) = weak.upgrade() else { return };
            if !ui.get_player_media_loaded() {
                if ui.get_player_state() == "loading" || ui.get_player_state() == "resolving" {
                    ui.set_player_state("paused".into());
                    ui.set_playing(false);
                } else if ui.get_player_state() == "paused" {
                    ui.set_player_state("loading".into());
                    ui.set_playing(true);
                }
                return;
            }
            let Some(player) = &player else {
                show_error(&ui, "libmpv is not available");
                return;
            };
            match player.toggle_pause() {
                Ok(paused) => {
                    ui.set_playing(!paused);
                    ui.set_player_state(if paused {
                        "paused".into()
                    } else {
                        "playing".into()
                    });
                    if paused {
                        // Checkpoint on pause instead of waiting for the next
                        // periodic tick, which can be up to 10 s away.
                        checkpoint_pause_position(&ctx_toggle, player);
                    }
                }
                Err(error) => show_error(&ui, error.to_string()),
            }
        });
    }

    {
        let weak = ui.as_weak();
        let ctx_retry = ctx.clone();
        ui.on_retry_current_playback(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_player_error_message(String::new().into());
            let current_item = ctx_retry
                .playback
                .current_playing_item
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if let Some(item) = current_item {
                crate::playback::start_item_playback_with_resume_ctx(&ui, &ctx_retry, item, None);
            } else if let Some(player) = &ctx_retry.player {
                let position = player.position().unwrap_or(0.0).max(0.0);
                match player.retry_current_at(position) {
                    Ok(()) => {
                        ui.set_status("Retrying playback…".into());
                        ui.set_status_color(slint::Color::from_rgb_u8(154, 160, 180));
                    }
                    Err(error) => show_error(&ui, error.to_string()),
                }
            }
        });
    }

    {
        let weak = ui.as_weak();
        let player = player.clone();
        ui.on_seek_to(move |seconds| {
            let Some(ui) = weak.upgrade() else { return };
            if !ui.get_player_media_loaded() {
                return;
            }
            let Some(player) = &player else { return };
            if let Err(error) = player.seek_absolute(seconds as f64) {
                show_error(&ui, error.to_string());
            }
        });
    }

    {
        let weak = ui.as_weak();
        let player = player.clone();
        ui.on_seek_relative(move |seconds| {
            let Some(ui) = weak.upgrade() else { return };
            if !ui.get_player_media_loaded() {
                return;
            }
            let Some(player) = &player else { return };
            if let Err(error) = player.seek_relative(seconds as f64) {
                show_error(&ui, error.to_string());
            }
        });
    }

    {
        let weak = ui.as_weak();
        let player = player.clone();
        let seek_repeat_state = seek_repeat_state.clone();
        let seek_feedback_generation = seek_feedback_generation.clone();
        ui.on_seek_with_acceleration(move |direction| {
            let Some(ui) = weak.upgrade() else { return };
            if (!ui.get_player_media_loaded() && !ui.get_has_active_media())
                || !matches!(direction, -1 | 1)
            {
                return;
            }
            let Some(player) = &player else { return };
            let base_step = ui.get_seek_step_sec().max(1);
            let now = Instant::now();
            let step = {
                let Ok(mut state) = seek_repeat_state.lock() else {
                    return;
                };
                let is_repeat = state.direction == direction
                    && state.base_step_seconds == base_step
                    && state
                        .last_seek_at
                        .is_some_and(|last| now.duration_since(last) <= Duration::from_secs(1));
                let step = if is_repeat {
                    state.next_step_seconds.max(base_step)
                } else {
                    base_step
                };
                state.direction = direction;
                state.base_step_seconds = base_step;
                state.next_step_seconds = (step + base_step).min(60);
                state.last_seek_at = Some(now);
                step
            };
            let delta_seconds = direction * step;
            if let Err(error) = player.seek_relative(delta_seconds as f64) {
                show_error(&ui, error.to_string());
                return;
            }

            let feedback = format!("{delta_seconds:+}s");
            ui.set_seek_feedback(feedback.into());
            let feedback_id = seek_feedback_generation.fetch_add(1, Ordering::SeqCst) + 1;
            let feedback_generation = seek_feedback_generation.clone();
            let weak = weak.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(1500));
                if feedback_generation.load(Ordering::SeqCst) != feedback_id {
                    return;
                }
                let _ = slint::invoke_from_event_loop(move || {
                    if feedback_generation.load(Ordering::SeqCst) == feedback_id
                        && let Some(ui) = weak.upgrade()
                    {
                        ui.set_seek_feedback("".into());
                    }
                });
            });
        });
    }

    {
        let weak = ui.as_weak();
        let player = player.clone();
        ui.on_set_volume(move |volume| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(player) = &player else { return };
            let is_muted = ui.get_muted() || player.is_muted();
            let (volume, new_muted) = compute_volume_state(volume, is_muted);
            if let Err(error) = player.set_volume(volume as f64) {
                show_error(&ui, error.to_string());
            }
            ui.set_volume(volume);
            if is_muted && !new_muted {
                let _ = player.set_muted(false);
                ui.set_muted(false);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_volume_clamping_and_unmuting_rules() {
        assert_eq!(compute_volume_state(120.0, true), (100.0, false));
        assert_eq!(compute_volume_state(-15.0, true), (0.0, true));
        assert_eq!(compute_volume_state(45.0, true), (45.0, false));
        assert_eq!(compute_volume_state(0.0, true), (0.0, true));
        assert_eq!(compute_volume_state(60.0, false), (60.0, false));
    }
}
