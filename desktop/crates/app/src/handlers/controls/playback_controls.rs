//! Play/pause, retry, seeking and volume.

use crate::MainWindow;
use crate::context::AppContext;
use crate::playback::{
    QuietOutcome, SEEK_TRAILING_QUIET_MS, SeekCoordinator, format_time, show_error,
};
use adult_hub_player::Player;
use slint::ComponentHandle;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use std::time::Instant;

fn lock_seek(state: &Arc<Mutex<SeekCoordinator>>) -> MutexGuard<'_, SeekCoordinator> {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn current_position(player: &Player, ui: &MainWindow) -> f64 {
    player
        .position()
        .filter(|value| value.is_finite())
        .unwrap_or_else(|| ui.get_position() as f64)
        .max(0.0)
}

fn current_duration(player: &Player, ui: &MainWindow) -> f64 {
    player
        .duration()
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or_else(|| ui.get_duration() as f64)
}

fn show_seek_preview(ui: &MainWindow, target: f64) {
    ui.set_position(target as f32);
    ui.set_position_text(format_time(target).into());
}

fn commit_absolute_seek(
    ui: &MainWindow,
    player: &Player,
    seek_state: &Arc<Mutex<SeekCoordinator>>,
    target: f64,
) -> bool {
    if let Err(error) = player.seek_absolute(target) {
        show_error(ui, error.to_string());
        lock_seek(seek_state).cancel_pending();
        return false;
    }
    true
}

fn schedule_quiet_timer(
    weak: slint::Weak<MainWindow>,
    player: Option<Arc<Player>>,
    seek_state: Arc<Mutex<SeekCoordinator>>,
    timer_slot: Rc<RefCell<Option<slint::Timer>>>,
    token: u64,
    delay: Duration,
) {
    let timer = slint::Timer::default();
    let weak_next = weak.clone();
    let player_next = player.clone();
    let state_next = seek_state.clone();
    let slot_next = timer_slot.clone();
    timer.start(slint::TimerMode::SingleShot, delay, move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some(player) = player.as_ref() else {
            return;
        };
        if !ui.get_has_active_media() || !ui.get_player_media_loaded() {
            lock_seek(&seek_state).cancel_pending();
            return;
        }
        if player.reopen_pending() {
            // A recovery reopen is replacing this stream right now: the seek
            // would land on the outgoing demuxer and be lost, while the
            // reopen reads a burst the coordinator is about to retire. Wait
            // one short beat; if the reopen fails, the media check above
            // retires the burst on the next fire.
            //
            // A reopen that reports neither `EndFile` nor a failure satisfies
            // none of those exits, so the deferral needs its own ceiling: past
            // the coordinator's hold limit the owed commit is given up rather
            // than re-armed forever, which also stops the retry path from
            // inheriting a target that can never land.
            if lock_seek(&seek_state).burst_hold_expired(Instant::now()) {
                lock_seek(&seek_state).cancel_pending();
                return;
            }
            schedule_quiet_timer(
                weak_next.clone(),
                player_next.clone(),
                state_next.clone(),
                slot_next.clone(),
                token,
                Duration::from_millis(500),
            );
            return;
        }
        let now = Instant::now();
        let outcome = {
            let mut state = lock_seek(&seek_state);
            state.close_burst(token, now, player.load_generation())
        };
        match outcome {
            QuietOutcome::Idle => {}
            QuietOutcome::Issue(target) => {
                if commit_absolute_seek(&ui, player, &seek_state, target) {
                    if let Some(preview) = lock_seek(&seek_state).preview_target() {
                        show_seek_preview(&ui, preview);
                    }
                }
            }
            QuietOutcome::Reschedule(remaining) => {
                schedule_quiet_timer(
                    weak_next.clone(),
                    player_next.clone(),
                    state_next.clone(),
                    slot_next.clone(),
                    token,
                    remaining,
                );
            }
        }
    });
    *timer_slot.borrow_mut() = Some(timer);
}

/// Polling hook: retires a seek preview once libmpv reaches the requested target.
/// Returns true while polling must keep showing the preview instead of stale `time-pos`.
pub(crate) fn poll_pending_seek(ui: &MainWindow, player: &Player, ctx: &AppContext) -> bool {
    if !ui.get_has_active_media() || !ui.get_player_media_loaded() {
        lock_seek(&ctx.playback.seek).cancel_pending();
        return false;
    }
    let now = Instant::now();
    let position = player.position();
    let seeking = player.get_string("seeking").as_deref() == Some("yes");
    let (preview_active, preview) = {
        let mut state = lock_seek(&ctx.playback.seek);
        let active = state.on_player_position(position, seeking, now, player.load_generation());
        (active, state.preview_target())
    };
    if preview_active && let Some(target) = preview {
        show_seek_preview(ui, target);
    }
    preview_active
}

fn compute_volume_state(vol: f32, muted: bool) -> (f32, bool) {
    let clamped = vol.clamp(0.0, 100.0);
    let new_muted = if clamped > 0.0 && muted { false } else { muted };
    (clamped, new_muted)
}

/// Records the position reached when the user pauses: the local checkpoint and
/// one immediate progress report, both for the item that is playing.
fn checkpoint_pause_position(ctx: &AppContext, player: &Player) {
    let Some(item) = ctx
        .playback
        .current_playing_item
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
    else {
        return;
    };
    let pending_preview = lock_seek(&ctx.playback.seek).preview_target();
    let position_seconds = pending_preview
        .unwrap_or_else(|| player.position().unwrap_or(0.0).max(0.0))
        .max(0.0);
    let position_ms = (position_seconds * 1000.0) as u64;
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
    let seek_state = ctx.playback.seek.clone();
    let seek_timer_slot: Rc<RefCell<Option<slint::Timer>>> = Rc::new(RefCell::new(None));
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
                    // The panel state is the resume signal the FileLoaded
                    // handler reads: "loading" makes `file_loaded_pause` hand
                    // the captured retry pause back to a viewer who just
                    // explicitly resumed, re-pausing the moment the stream
                    // lands. "playing" records the intent instead.
                    ui.set_player_state("playing".into());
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
        let seek_state = seek_state.clone();
        let seek_timer_slot = seek_timer_slot.clone();
        ui.on_seek_to(move |seconds| {
            let Some(ui) = weak.upgrade() else { return };
            if !ui.get_player_media_loaded() {
                return;
            }
            let Some(player) = player.as_ref() else {
                return;
            };
            let now = Instant::now();
            let duration = current_duration(player, &ui);
            let target = {
                let mut state = lock_seek(&seek_state);
                state.seek_absolute(seconds as f64, duration, now, player.load_generation())
            };
            // A slider release commits one absolute target; an older burst timer is stale.
            seek_timer_slot.borrow_mut().take();
            if commit_absolute_seek(&ui, player, &seek_state, target) {
                show_seek_preview(&ui, target);
            }
        });
    }

    {
        let weak = ui.as_weak();
        let player = player.clone();
        let seek_state = seek_state.clone();
        let seek_timer_slot = seek_timer_slot.clone();
        ui.on_seek_relative(move |seconds| {
            let Some(ui) = weak.upgrade() else { return };
            if !ui.get_player_media_loaded() {
                return;
            }
            let Some(active_player) = player.as_ref() else {
                return;
            };
            let now = Instant::now();
            let duration = current_duration(active_player, &ui);
            let position = current_position(active_player, &ui);
            let outcome = {
                let mut state = lock_seek(&seek_state);
                state.seek_relative_fixed(
                    seconds as f64,
                    duration,
                    position,
                    now,
                    active_player.load_generation(),
                )
            };
            let Some(outcome) = outcome else { return };
            if outcome.send
                && !commit_absolute_seek(&ui, active_player, &seek_state, outcome.target)
            {
                return;
            }
            if let Some(preview) = lock_seek(&seek_state).preview_target() {
                show_seek_preview(&ui, preview);
            }
            schedule_quiet_timer(
                weak.clone(),
                player.clone(),
                seek_state.clone(),
                seek_timer_slot.clone(),
                outcome.token,
                Duration::from_millis(SEEK_TRAILING_QUIET_MS),
            );
        });
    }

    {
        let weak = ui.as_weak();
        let player = player.clone();
        let seek_state = seek_state.clone();
        let seek_timer_slot = seek_timer_slot.clone();
        let seek_feedback_generation = seek_feedback_generation.clone();
        ui.on_seek_with_acceleration(move |direction| {
            let Some(ui) = weak.upgrade() else { return };
            if (!ui.get_player_media_loaded() && !ui.get_has_active_media())
                || !matches!(direction, -1 | 1)
            {
                return;
            }
            let Some(active_player) = player.as_ref() else {
                return;
            };
            let base_step = ui.get_seek_step_sec().max(1);
            let now = Instant::now();
            let duration = current_duration(active_player, &ui);
            let position = current_position(active_player, &ui);
            let outcome = {
                let mut state = lock_seek(&seek_state);
                state.seek_relative(
                    direction,
                    base_step,
                    true,
                    duration,
                    position,
                    now,
                    active_player.load_generation(),
                )
            };
            let Some(outcome) = outcome else { return };
            if outcome.send
                && !commit_absolute_seek(&ui, active_player, &seek_state, outcome.target)
            {
                return;
            }
            if let Some(preview) = lock_seek(&seek_state).preview_target() {
                show_seek_preview(&ui, preview);
            }
            schedule_quiet_timer(
                weak.clone(),
                player.clone(),
                seek_state.clone(),
                seek_timer_slot.clone(),
                outcome.token,
                Duration::from_millis(SEEK_TRAILING_QUIET_MS),
            );

            let feedback = format!("{:+.0}s", outcome.signed_delta);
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
