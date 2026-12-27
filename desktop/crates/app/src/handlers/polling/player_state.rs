//! The per-tick player state sync: buffering/stall accounting, the position and
//! duration mirroring and the bounded automatic retry.
use super::recovery::{
    DropoutTracker, PlaybackObservation, PlaybackVerdict, classify_playback_observation,
    seek_is_in_flight,
};
use super::{MAX_AUTOMATIC_RETRIES, classify_stall_cause};
use crate::MainWindow;
use crate::context::AppContext;
use crate::playback::{WatchInput, format_time, show_error, show_playback_error, stats_text};
use adult_hub_player::Player;
use slint::ComponentHandle;
use slint::winit_030::WinitWindowAccessor;
use std::time::{Duration, Instant};

/// The position to judge an EOF by: mpv releases `time-pos` as soon as the file
/// unloads, so fall back to the value the UI mirrored on the last tick.
pub(super) fn observed_position(player: &Player, ui: &MainWindow) -> Option<f64> {
    if let Some(position) = player
        .position()
        .filter(|value| value.is_finite() && *value > 0.0)
    {
        return Some(position);
    }
    let mirrored = ui.get_position() as f64;
    (mirrored.is_finite() && mirrored > 0.0).then_some(mirrored)
}

/// The duration to judge an EOF by, with the same fallback as the position.
pub(super) fn observed_duration(player: &Player, ui: &MainWindow) -> Option<f64> {
    if let Some(duration) = player
        .duration()
        .filter(|value| value.is_finite() && *value > 0.0)
    {
        return Some(duration);
    }
    let mirrored = ui.get_duration() as f64;
    (mirrored.is_finite() && mirrored > 0.0).then_some(mirrored)
}

/// Queue an automatic retry of the current source at `position_seconds` and
/// mirror the retry state into the player panel. Returns false when the retry
/// budget is exhausted, so the caller can surface the failure instead.
pub(super) fn schedule_automatic_retry(
    ui: &MainWindow,
    player: &Player,
    recovery: &mut PlaybackRecovery,
    reason: &str,
    position_seconds: f64,
) -> bool {
    if recovery.retries >= MAX_AUTOMATIC_RETRIES {
        return false;
    }
    recovery.retries += 1;
    recovery.retry_in_flight = false;
    recovery.position_seconds = position_seconds;
    let delay_seconds = 1_u64 << (recovery.retries - 1);
    crate::log_debug(&format!(
        "playback: {reason}, retry {}/{} in {}s",
        recovery.retries, MAX_AUTOMATIC_RETRIES, delay_seconds
    ));
    recovery.retry_at = Some(Instant::now() + Duration::from_secs(delay_seconds));
    recovery.source_generation = player.load_generation();
    recovery.loaded_at = None;
    ui.set_player_state("loading".into());
    ui.set_player_loading_message(
        format!("Connection interrupted · retrying in {delay_seconds}s…").into(),
    );
    ui.set_status(
        format!(
            "Connection interrupted · retry {}/{} in {}s",
            recovery.retries, MAX_AUTOMATIC_RETRIES, delay_seconds
        )
        .into(),
    );
    ui.set_status_color(slint::Color::from_rgb_u8(255, 180, 100));
    true
}

#[derive(Default)]
pub struct StallTracker {
    pub count: u32,
    pub total_duration: Duration,
    pub stall_start: Option<Instant>,
    pub stall_start_dropped_frames: u64,
    pub stall_start_fw_bytes: u64,
    pub stall_start_cache_secs: f64,
    pub stall_start_raw_input_rate: Option<f64>,
    pub stall_start_video_bitrate: Option<f64>,
    pub active_generation: u64,
}

/// Measures the user-felt cost of a seek: from the seek command until the
/// demuxer is delivering data at the new position again.
#[derive(Default)]
pub struct SeekResumeTracker {
    /// The seek currently being timed, if any.
    started: Option<Instant>,
    /// The seek whose measurement already finished; prevents re-arming on the
    /// still-remembered `last_seek` value of an already measured seek.
    measured_seek: Option<Instant>,
    count: u32,
    total_ms: f64,
    last_ms: Option<f64>,
}

/// One tick of seek-resume accounting: arm on a fresh seek, finish once the
/// player is flowing at the target position again.
fn poll_seek_resume(player: &Player, ui: &MainWindow, tracker: &mut SeekResumeTracker) {
    if let Some(seek_time) = player
        .last_seek_time()
        .filter(|time| tracker.measured_seek != Some(*time))
        && tracker.started != Some(seek_time)
    {
        tracker.started = Some(seek_time);
    }
    let Some(start) = tracker.started else { return };

    let paused_for_cache = player.get_string("paused-for-cache").as_deref() == Some("yes");
    let user_paused = player.is_paused() && !paused_for_cache;
    if user_paused {
        // A seek while paused is not a resume-latency sample.
        tracker.measured_seek = player.last_seek_time();
        tracker.started = None;
        return;
    }

    let idle = player.get_string("idle-active").as_deref() == Some("yes");
    let seeking = player.get_string("seeking").as_deref() == Some("yes");
    let cache_secs = player.get_f64("demuxer-cache-duration").unwrap_or(0.0);
    let flowing =
        ui.get_player_media_loaded() && !idle && !seeking && !paused_for_cache && cache_secs > 0.05;
    if !flowing {
        return;
    }

    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    tracker.started = None;
    tracker.measured_seek = player.last_seek_time();
    tracker.count += 1;
    tracker.total_ms += elapsed_ms;
    tracker.last_ms = Some(elapsed_ms);
    player.update_seek_resume_summary(tracker.count, tracker.total_ms, tracker.last_ms);
    crate::log_debug(&format!(
        "playback: seek #{} resumed in {elapsed_ms:.0} ms",
        tracker.count
    ));
}

#[derive(Default)]
pub(super) struct PlaybackRecovery {
    pub(super) retries: u8,
    pub(super) retry_at: Option<Instant>,
    pub(super) position_seconds: f64,
    pub(super) retry_in_flight: bool,
    pub(super) loaded_at: Option<Instant>,
    pub(super) source_generation: u64,
    pub(super) load_requested_at: Option<Instant>,
}

/// A window the user is not looking at: hidden, minimised, or behind another
/// application.
///
/// The software renderer draws mpv into a window of its own, so focus on the Slint
/// window says nothing about the picture there and only visibility is trusted.
fn window_in_background(ui: &MainWindow) -> bool {
    if !ui.window().is_visible() {
        return true;
    }
    let software_renderer = ui.get_software_ui_renderer();
    ui.window()
        .with_winit_window(|window| {
            window.is_minimized().unwrap_or(false) || (!software_renderer && !window.has_focus())
        })
        .unwrap_or(false)
}

/// What the watch-time clock may credit for this tick.
///
/// A frame only exists once mpv reports decoded dimensions for the current file,
/// so an idle or still-opening player is "loaded but not presented": the wait for
/// the picture is measured as start latency, never as watched time.
fn watch_input(
    ui: &MainWindow,
    player: &Player,
    idle: bool,
    paused: bool,
    buffering: bool,
    seeking: bool,
) -> WatchInput {
    let media_loaded = ui.get_player_media_loaded();
    let presented = media_loaded
        && !idle
        && player
            .get_u32("dwidth")
            .or_else(|| player.get_u32("width"))
            .is_some_and(|width| width > 0);
    WatchInput {
        media_loaded,
        presented,
        paused,
        buffering,
        seeking,
        in_background: window_in_background(ui),
    }
}

/// One tick's worth of player state: buffer health and stall recovery, the
/// position/duration/volume mirroring and the HUD. Returns the `idle-active`
/// flag the rest of the tick needs.
pub(super) fn report_player_state(
    ui: &MainWindow,
    player: &Player,
    ctx_handle: &AppContext,
    tick: &mut u64,
    recovery: &mut PlaybackRecovery,
    stall_tracker: &mut StallTracker,
    seek_tracker: &mut SeekResumeTracker,
    dropouts: &mut DropoutTracker,
    position_preview_active: bool,
) -> bool {
    // Whether the buffer starved at any point in this tick; it only becomes known
    // inside the media branch but the watch clock needs it outside.
    let mut buffering = false;

    if ui.get_player_media_loaded() {
        let cur_gen = player.load_generation();
        if cur_gen != stall_tracker.active_generation {
            *stall_tracker = StallTracker {
                active_generation: cur_gen,
                ..Default::default()
            };
            *seek_tracker = SeekResumeTracker::default();
        }

        let paused_for_cache = player.get_string("paused-for-cache").as_deref() == Some("yes");
        buffering = paused_for_cache;
        let req_id = ctx_handle.session_ctrl.current_request_id();

        if paused_for_cache && !player.is_paused() {
            if ui.get_player_state() != "buffering" {
                ui.set_player_state("buffering".into());
            }

            if stall_tracker.stall_start.is_none() {
                let now = Instant::now();
                stall_tracker.stall_start = Some(now);
                stall_tracker.count += 1;

                let stats = player.stats();
                stall_tracker.stall_start_dropped_frames = stats.dropped_frames.unwrap_or(0);
                stall_tracker.stall_start_fw_bytes = stats.cache_forward_bytes.unwrap_or(0);
                stall_tracker.stall_start_cache_secs = stats.cache_duration_secs.unwrap_or(0.0);
                stall_tracker.stall_start_raw_input_rate = stats.raw_input_rate_bps;
                stall_tracker.stall_start_video_bitrate = stats.video_bitrate;

                let dl_rate_str = match stats.raw_input_rate_bps {
                    Some(rate) => {
                        let mbps = (rate * 8.0) / 1_000_000.0;
                        let mbs = rate / (1024.0 * 1024.0);
                        format!("{mbps:.2} Mbit/s ({mbs:.2} MB/s)")
                    }
                    None => "N/A".to_string(),
                };
                let vbitrate_str = match stats.video_bitrate {
                    Some(vb) => format!("{:.2} Mbit/s", vb / 1_000_000.0),
                    None => "N/A".to_string(),
                };

                crate::log_debug(&format!(
                    "playback req={req_id}: stall #{} started: pos={:.2}s, video_bitrate={}, dl_rate={}, cache_secs={:.2}s, cache_fw_bytes={}",
                    stall_tracker.count,
                    player.position().unwrap_or(0.0),
                    vbitrate_str,
                    dl_rate_str,
                    stall_tracker.stall_start_cache_secs,
                    stall_tracker.stall_start_fw_bytes,
                ));
                crate::diagnostics::GLOBAL_LOG.w(
                "Player",
                &format!(
                    "Playback stall #{} started (req={}): buffer cache starved (0.0s), dl_rate={}, vbitrate={}",
                    stall_tracker.count,
                    req_id,
                    dl_rate_str,
                    vbitrate_str,
                ),
            );
            }
        } else {
            if let Some(start_time) = stall_tracker.stall_start.take() {
                let stall_duration = start_time.elapsed();
                stall_tracker.total_duration += stall_duration;

                let stats = player.stats();
                let current_dropped = stats.dropped_frames.unwrap_or(0);
                let dropped_diff =
                    current_dropped.saturating_sub(stall_tracker.stall_start_dropped_frames);
                let current_input_rate = stats.raw_input_rate_bps;
                let active_profile = player.buffer_profile();

                let cause = classify_stall_cause(
                    start_time,
                    player.last_seek_time(),
                    player.last_load_time(),
                    dropped_diff,
                    stall_tracker.stall_start_fw_bytes,
                    stall_tracker.stall_start_cache_secs,
                    stall_tracker.stall_start_video_bitrate,
                    stall_tracker.stall_start_raw_input_rate,
                    current_input_rate,
                    active_profile,
                );

                let diag_str = cause.as_str().to_string();
                player.update_stall_summary(
                    stall_tracker.count,
                    stall_tracker.total_duration.as_secs_f64(),
                    Some(diag_str.clone()),
                );

                crate::log_debug(&format!(
                    "playback req={req_id}: stall #{} resolved in {:.2}s (total stalled: {:.2}s), cause: {diag_str}",
                    stall_tracker.count,
                    stall_duration.as_secs_f64(),
                    stall_tracker.total_duration.as_secs_f64(),
                ));
                crate::diagnostics::GLOBAL_LOG.i(
                "Player",
                &format!(
                    "Playback stall #{} resolved in {:.2}s (cause: {diag_str}, total stalled: {:.2}s)",
                    stall_tracker.count,
                    stall_duration.as_secs_f64(),
                    stall_tracker.total_duration.as_secs_f64(),
                ),
            );
            }

            if ui.get_player_state() == "buffering" {
                ui.set_player_state(if player.is_paused() {
                    "paused".into()
                } else {
                    "playing".into()
                });
            }
        }
    }

    if let Some(retry_at) = recovery.retry_at
        && Instant::now() >= retry_at
    {
        recovery.retry_at = None;
        if player.load_generation() != recovery.source_generation {
            *recovery = PlaybackRecovery::default();
        } else {
            recovery.retry_in_flight = true;
            if let Err(error) = player.retry_current_at(recovery.position_seconds) {
                recovery.retry_in_flight = false;
                recovery.loaded_at = None;
                show_error(ui, format!("Automatic playback retry failed: {error}"));
            } else {
                ui.set_status(
                    format!(
                        "Retrying connection ({}/{MAX_AUTOMATIC_RETRIES})…",
                        recovery.retries
                    )
                    .into(),
                );
                ui.set_status_color(slint::Color::from_rgb_u8(255, 180, 100));
            }
        }
    }

    let idle = player.get_string("idle-active").as_deref() == Some("yes");
    let seek_in_flight = seek_is_in_flight(player.last_seek_time(), Instant::now());
    let (idle_ticks, generation_ticks) = dropouts.observe(player, idle);
    let observation = PlaybackObservation {
        idle_active: idle,
        eof_reached: player.get_string("eof-reached").as_deref() == Some("yes"),
        position: observed_position(player, ui),
        duration: observed_duration(player, ui),
        seek_in_flight,
        idle_ticks,
        generation_stable_ticks: generation_ticks,
    };
    let verdict = classify_playback_observation(observation);

    // mpv goes idle for a moment on every seek (it unloads the demuxer before
    // reopening the stream), so the idle flag on its own must not be mirrored
    // as "the user paused".
    let paused = player.is_paused() || (idle && !seek_in_flight);
    if paused == ui.get_playing() {
        ui.set_playing(!paused);
    }

    poll_seek_resume(player, ui, seek_tracker);

    // The session clock, fed once per tick: it credits the interval that just
    // ended, so pausing, seeking, buffering and a window the user walked away
    // from stop it without any of that time being subtracted afterwards.
    let seeking = seek_in_flight || player.get_string("seeking").as_deref() == Some("yes");
    let load = player.last_load_time();
    let input = watch_input(ui, player, idle, paused, buffering, seeking);
    ctx_handle
        .playback
        .watch
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .observe(Instant::now(), input, load);

    if ui.get_is_switching_movie() && ui.get_player_media_loaded() && ui.get_software_ui_renderer()
    {
        ui.set_is_switching_movie(false);
    }

    // A file that vanishes without an end file leaves mpv idle while the panel
    // still claims playback. Recover instead of leaving an empty player.
    if verdict == PlaybackVerdict::Dropped
        && ui.get_player_media_loaded()
        && ui.get_has_active_media()
        && !ui.get_is_switching_movie()
        && recovery.retry_at.is_none()
        && !recovery.retry_in_flight
    {
        crate::diagnostics::GLOBAL_LOG.w(
            "Player",
            &format!("mpv stayed idle for {idle_ticks} ticks without an end file"),
        );
        let position = observation.position.unwrap_or(0.0);
        if !schedule_automatic_retry(ui, player, recovery, "mpv dropped the media", position) {
            recovery.retry_at = None;
            recovery.retry_in_flight = false;
            ui.set_player_state("failed".into());
            show_playback_error(
                ui,
                "Playback stopped unexpectedly",
                "The player lost the stream. Check the connection and retry.",
            );
        }
    }

    if !paused
        && recovery
            .loaded_at
            .is_some_and(|loaded_at| loaded_at.elapsed() >= Duration::from_secs(15))
    {
        recovery.retries = 0;
        recovery.loaded_at = None;
    }

    if !position_preview_active
        && let Some(position) = player.position()
        && (position - ui.get_position() as f64).abs() > 0.05
    {
        ui.set_position(position as f32);
        ui.set_position_text(format_time(position).into());
    }

    if let Some(duration) = player.duration()
        && (duration - ui.get_duration() as f64).abs() > 0.25
    {
        ui.set_duration(duration as f32);
        ui.set_duration_text(format_time(duration).into());
    }

    if let Some(volume) = player.volume()
        && (volume - ui.get_volume() as f64).abs() > 0.5
    {
        ui.set_volume(volume as f32);
    }

    *tick = tick.wrapping_add(1);
    if ui.get_hud_visible() && *tick % 5 == 0 {
        ui.set_hud_text(stats_text(&player.stats()).into());
    }
    idle
}
