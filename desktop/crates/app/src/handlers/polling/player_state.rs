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

const STABLE_PLAYBACK_RESET_WINDOW: Duration = Duration::from_secs(15);

/// Picks the position to judge an EOF or schedule a retry by.
///
/// mpv releases `time-pos` while unloading and can briefly report `0.0` while
/// reopening at a resume offset, so fall back to the mirrored UI reading and,
/// while recovery for the same source still has an unlanded target, to
/// `recovery_position`.
pub(super) fn effective_observed_position(
    player_position: Option<f64>,
    ui_position: f64,
    recovery_position: f64,
    preserve_recovery_position: bool,
) -> Option<f64> {
    if let Some(position) = player_position.filter(|value| value.is_finite() && *value > 0.0) {
        return Some(position);
    }
    if ui_position.is_finite() && ui_position > 0.0 {
        return Some(ui_position);
    }
    if preserve_recovery_position && recovery_position.is_finite() && recovery_position > 0.0 {
        return Some(recovery_position);
    }
    None
}

/// Prevents a transient `0.0` reading from overwriting the UI clock while a
/// retry reopen is still seeking back to `recovery_position`.
pub(super) fn should_suppress_position_reset(
    position: f64,
    recovery_position: f64,
    preserve_recovery_position: bool,
) -> bool {
    preserve_recovery_position && position <= 0.5 && recovery_position > 1.5
}

/// The position to judge an EOF by: mpv releases `time-pos` as soon as the file
/// unloads, so fall back to the value the UI mirrored on the last tick or to
/// the pending recovery position.
pub(super) fn observed_position(
    player: &Player,
    ui: &MainWindow,
    recovery: &PlaybackRecovery,
) -> Option<f64> {
    effective_observed_position(
        player.position(),
        ui.get_position() as f64,
        recovery.position_seconds,
        recovery.has_pending_position(player.load_generation()),
    )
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
    let Some(delay_seconds) = recovery.arm_retry(
        player.load_generation(),
        position_seconds,
        player.is_paused(),
        Instant::now(),
        MAX_AUTOMATIC_RETRIES,
    ) else {
        return false;
    };
    crate::log_debug(&format!(
        "playback: {reason}, retry {}/{} in {}s",
        recovery.retries, MAX_AUTOMATIC_RETRIES, delay_seconds
    ));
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
    pub(super) source_generation: u64,
    pub(super) load_requested_at: Option<Instant>,
    /// Whether the stream was user-paused when a retry was armed, so the
    /// reopen can hand the pause back even if mpv has not applied it yet.
    pub(super) paused: bool,
    /// Set while the route probe says there is no path to the server; a due
    /// retry waits instead of spending its budget on a dead interface.
    pub(super) network_offline: bool,
    /// A `Returned` link signal armed this watch: (armed at, consecutive
    /// stalled samples). The rescue reopen for a stream the handover quietly
    /// black-holes is armed once `paused-for-cache` persists, not from the
    /// single sample taken at the instant of the signal.
    pub(super) route_return_watch: Option<(Instant, u8)>,
    /// When an mpv log line last named a transport failure. `EndFile` only
    /// carries the generic "loading failed"; the reason sits in the log
    /// stream, so a recent line rescues the transient classification.
    pub(super) last_transport_log_at: Option<Instant>,
    healthy_playback: Duration,
    healthy_last_tick: Option<Instant>,
}

impl PlaybackRecovery {
    pub(super) fn reset_for_new_source(&mut self, generation: u64) {
        // The offline flag describes the link, not the source: switching films
        // while disconnected must not start firing retries into the dead
        // interface. It clears with the next `Returned` signal.
        let network_offline = self.network_offline;
        *self = Self {
            source_generation: generation,
            network_offline,
            ..Self::default()
        };
    }

    /// The retry bookkeeping of `schedule_automatic_retry`, free of handles and
    /// clocks so the budget, the backoff and the generation reset are testable.
    /// Returns the delay the caller should mirror to the UI, or `None` when the
    /// budget is exhausted.
    pub(super) fn arm_retry(
        &mut self,
        generation: u64,
        position: f64,
        paused: bool,
        now: Instant,
        max_retries: u8,
    ) -> Option<u64> {
        if self.source_generation != generation {
            self.reset_for_new_source(generation);
        }
        if self.retries >= max_retries {
            return None;
        }
        self.retries += 1;
        self.retry_in_flight = false;
        self.position_seconds = position;
        self.paused = paused;
        let delay_seconds = 1_u64 << (self.retries - 1);
        self.retry_at = Some(now + Duration::from_secs(delay_seconds));
        self.source_generation = generation;
        self.healthy_playback = Duration::ZERO;
        self.healthy_last_tick = None;
        Some(delay_seconds)
    }

    /// Keeps the retry budget across reloads of the same source until playback
    /// actually runs continuously without buffering.
    pub(super) fn on_file_loaded(&mut self, generation: u64) {
        if self.source_generation != generation {
            self.reset_for_new_source(generation);
            return;
        }
        if self.retry_in_flight || self.retry_at.is_some() || self.retries > 0 {
            self.retry_in_flight = false;
            self.retry_at = None;
            self.healthy_playback = Duration::ZERO;
            self.healthy_last_tick = None;
        } else {
            self.retries = 0;
            self.retry_at = None;
        }
        // The stream is up: nothing left to watch for a stall to rescue, and
        // old log lines must not classify a much later failure.
        self.route_return_watch = None;
        self.last_transport_log_at = None;
    }

    /// A duplicate EOF emitted while a retry for this source is already queued
    /// must not consume another retry attempt or cancel `retry_in_flight`.
    pub(super) fn should_ignore_duplicate_eof(&self, current_generation: u64) -> bool {
        self.retry_at.is_some() && self.source_generation == current_generation
    }

    /// True while a retry of the current source still needs to protect its
    /// target position from transient `0.0` / `None` readings during reopen.
    pub(super) fn has_pending_position(&self, current_generation: u64) -> bool {
        self.source_generation == current_generation
            && self.position_seconds.is_finite()
            && self.position_seconds > 0.0
            && (self.retry_in_flight
                || self.retry_at.is_some()
                || (self.retries > 0 && self.healthy_playback < Duration::from_secs(2)))
    }

    /// Advances the stable-playback clock that earns a retry-budget reset.
    ///
    /// Buffering, idle periods, seeks, reloads and pending retries clear the
    /// accumulated streak so a repeating 1s-play / buffering loop cannot reset
    /// `retries` back to zero and loop forever. A user pause only pauses the
    /// clock instead of counting pause time as healthy playback.
    pub(super) fn note_playback_health(
        &mut self,
        now: Instant,
        media_loaded: bool,
        paused: bool,
        buffering: bool,
        idle: bool,
        seek_in_flight: bool,
    ) {
        if !media_loaded
            || buffering
            || idle
            || seek_in_flight
            || self.retry_in_flight
            || self.retry_at.is_some()
        {
            self.healthy_playback = Duration::ZERO;
            self.healthy_last_tick = None;
            return;
        }
        if paused {
            self.healthy_last_tick = None;
            return;
        }
        if let Some(last) = self.healthy_last_tick {
            self.healthy_playback = self
                .healthy_playback
                .saturating_add(now.saturating_duration_since(last));
        }
        self.healthy_last_tick = Some(now);
        if self.healthy_playback >= STABLE_PLAYBACK_RESET_WINDOW {
            self.retries = 0;
            self.position_seconds = 0.0;
            self.healthy_playback = Duration::ZERO;
            self.healthy_last_tick = None;
        }
    }
}

/// How long a `Returned` link signal watches the stream for a stall before
/// giving up; a handover that recovers on its own must not arm rescues later.
const RETURN_WATCH_WINDOW: Duration = Duration::from_secs(45);
/// Consecutive stalled samples (~one per link tick) required before arming the
/// rescue reopen: right after a handover the cache refills and one sample of
/// `paused-for-cache` is normal.
const RETURN_WATCH_STALL_TICKS: u8 = 2;

/// What one stall sample means for an armed `Returned` watch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReturnWatch {
    /// Keep watching: the stream runs, or the stall is not confirmed yet.
    Waiting,
    /// The stall persisted through the link ticks: reopen now.
    Arm,
    /// The watch ran out of its window without confirming a stall.
    Expired,
}

/// Decide the fate of one watch sample. Pure so the window and the confirm
/// streak are testable without a window or a player.
pub(super) fn return_watch_verdict(age: Duration, stalled: bool, stall_streak: u8) -> ReturnWatch {
    if age >= RETURN_WATCH_WINDOW {
        ReturnWatch::Expired
    } else if stalled && stall_streak >= RETURN_WATCH_STALL_TICKS {
        ReturnWatch::Arm
    } else {
        ReturnWatch::Waiting
    }
}

/// The possible verdicts for a retry whose scheduled time has arrived.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum DueRetry {
    /// Nothing queued, or its backoff has not elapsed yet.
    None,
    /// The retry belongs to a source the viewer switched away from; firing it
    /// would reopen the new film at the old position and spend the budget it
    /// still needs, so the whole record is dropped.
    Stale,
    /// Due, but the route probe reports no path to the server: waiting costs
    /// no attempt and the next `Returned` signal fires it. Bounded by
    /// `RETRY_HOLD_LIMIT` so a permanently dead link still walks the budget.
    Hold,
    /// Due and live: reopen the source at `position_seconds`, which follows a
    /// seek the viewer made while the backoff waited.
    Fire { position_seconds: f64 },
}

/// Longest a queued retry waits for the link to return before it is spent on
/// an attempt anyway. The retry budget behind it is finite, so this cannot
/// loop.
const RETRY_HOLD_LIMIT: Duration = Duration::from_secs(60);

/// Decide what a due retry should do, given the live load generation, the link
/// flag and `pending_seek` — the seek the viewer made while the retry waited,
/// read off the seek coordinator, which clears it once the target lands or
/// times out. Pure so the stale-after-switch and offline-hold rules are
/// testable without a window.
pub(super) fn take_due_retry(
    recovery: &PlaybackRecovery,
    current_generation: u64,
    now: Instant,
    pending_seek: Option<f64>,
) -> DueRetry {
    let Some(retry_at) = recovery.retry_at else {
        return DueRetry::None;
    };
    if now < retry_at {
        return DueRetry::None;
    }
    if current_generation != recovery.source_generation {
        return DueRetry::Stale;
    }
    if recovery.network_offline && now.saturating_duration_since(retry_at) < RETRY_HOLD_LIMIT {
        return DueRetry::Hold;
    }
    DueRetry::Fire {
        position_seconds: pick_retry_position(Some(recovery.position_seconds), pending_seek),
    }
}

/// Slack under which a mirrored position already agrees with an unlanded seek
/// target. Matches the resume-enforcement tolerance in the FileLoaded handler.
const PENDING_SEEK_AGREEMENT: f64 = 1.5;

/// The position a recovery reopen should resume from. A seek the viewer made
/// but mpv could not land (the reopen that failed is exactly that seek) beats
/// every mirrored reading: `time-pos` is released during the teardown and the
/// UI clock still answers for the pre-seek position.
///
/// Callers read `pending_seek` straight off the seek coordinator: it clears
/// the target when it lands or times out, so a present one is unlanded. The
/// agreement check keeps the mirrored chain authoritative once the two
/// already point at the same place.
pub(super) fn pick_retry_position(observed: Option<f64>, pending_seek: Option<f64>) -> f64 {
    if let Some(target) = pending_seek
        && !observed.is_some_and(|position| (position - target).abs() <= PENDING_SEEK_AGREEMENT)
    {
        return target.max(0.0);
    }
    observed.unwrap_or(0.0).max(0.0)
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

    // A seek made while the backoff waited is where the viewer is now; the
    // coordinator only stands its target down once mpv lands or times out.
    let pending_seek = ctx_handle
        .playback
        .seek
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .preview_target();
    match take_due_retry(
        recovery,
        player.load_generation(),
        Instant::now(),
        pending_seek,
    ) {
        DueRetry::None => {}
        DueRetry::Hold => {
            // The panel promised "retrying in Ns"; while the link hold defers
            // it, the message has to say what is actually happening.
            if ui.get_player_state() == "loading"
                && !ui
                    .get_player_loading_message()
                    .starts_with("Connection lost · retry waiting")
            {
                ui.set_player_loading_message(
                    "Connection lost · retry waiting for the network…".into(),
                );
            }
        }
        DueRetry::Stale => recovery.reset_for_new_source(player.load_generation()),
        DueRetry::Fire { position_seconds } => {
            recovery.retry_at = None;
            recovery.retry_in_flight = true;
            // The position the reopen is actually issued at is the one the
            // following ticks have to protect from transient zero readings.
            recovery.position_seconds = position_seconds;
            if let Err(error) = player.retry_current_at(position_seconds) {
                recovery.retry_in_flight = false;
                recovery.healthy_playback = Duration::ZERO;
                recovery.healthy_last_tick = None;
                ui.set_player_state("failed".into());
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
        position: observed_position(player, ui, recovery),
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
        // A seek that never landed because of the drop is where the viewer is;
        // the coordinator only clears its target once it reaches or times out,
        // so reading it back beats a mirrored pre-seek position.
        let pending_seek = ctx_handle
            .playback
            .seek
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .preview_target();
        let position = pick_retry_position(observation.position, pending_seek);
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

    recovery.note_playback_health(
        Instant::now(),
        ui.get_player_media_loaded(),
        paused,
        buffering,
        idle,
        seek_in_flight,
    );

    let preserve_recovery_pos =
        recovery.has_pending_position(player.load_generation()) && !seek_in_flight;
    if !position_preview_active
        && let Some(position) = player.position()
        && !should_suppress_position_reset(
            position,
            recovery.position_seconds,
            preserve_recovery_pos,
        )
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playback::SeekCoordinator;

    #[test]
    fn arm_retry_backs_off_and_stops_at_the_budget() {
        let t0 = Instant::now();
        let mut recovery = PlaybackRecovery::default();
        assert_eq!(recovery.arm_retry(7, 610.0, true, t0, 3), Some(1));
        assert_eq!(recovery.retries, 1);
        assert!(recovery.paused, "the reopen owes the viewer the pause");
        assert_eq!(recovery.position_seconds, 610.0);
        assert_eq!(recovery.source_generation, 7);
        assert_eq!(recovery.arm_retry(7, 620.0, false, t0, 3), Some(2));
        assert_eq!(recovery.arm_retry(7, 630.0, false, t0, 3), Some(4));
        assert_eq!(
            recovery.arm_retry(7, 640.0, false, t0, 3),
            None,
            "three retries is the whole budget"
        );
        // A different film (new generation) starts a fresh budget and drops the
        // stale pause capture; the old source's queue never re-arms it.
        assert_eq!(recovery.arm_retry(8, 0.0, false, t0, 3), Some(1));
        assert_eq!(recovery.retries, 1);
        assert!(!recovery.paused);
    }

    #[test]
    fn due_retry_drops_stale_and_holds_offline_but_fires_live() {
        let t0 = Instant::now();
        let mut recovery = PlaybackRecovery::default();
        assert_eq!(recovery.arm_retry(9, 640.0, true, t0, 3), Some(1));
        let due = t0 + Duration::from_secs(1);
        // No seek was made while the retry waited: the queued position stands.
        let no_pending_seek = None;

        // Not due yet.
        assert_eq!(
            take_due_retry(
                &recovery,
                9,
                due - Duration::from_millis(500),
                no_pending_seek
            ),
            DueRetry::None
        );
        // The viewer switched films: the retry for the old source must be
        // dropped instead of reopening the new film at the old position.
        assert_eq!(
            take_due_retry(&recovery, 10, due, no_pending_seek),
            DueRetry::Stale
        );

        // Still live but the route is gone: hold, do not spend the attempt on
        // a dead interface.
        recovery.network_offline = true;
        assert_eq!(
            take_due_retry(&recovery, 9, due, no_pending_seek),
            DueRetry::Hold
        );
        // The hold is bounded: past the cap the retry fires anyway, so the
        // finite budget still walks to a terminal failure.
        assert_eq!(
            take_due_retry(&recovery, 9, due + RETRY_HOLD_LIMIT, no_pending_seek),
            DueRetry::Fire {
                position_seconds: 640.0
            }
        );
        // The link came back: fire at the protected position.
        recovery.network_offline = false;
        assert_eq!(
            take_due_retry(&recovery, 9, due, no_pending_seek),
            DueRetry::Fire {
                position_seconds: 640.0
            }
        );
    }

    /// The seek of a viewer who is not going to wait out the backoff: the
    /// stream died at 45:00, they drag the timeline to 46:00 while the panel
    /// still reads "retrying in 1s", and the reopen has to follow them.
    fn a_seek_to_46_minutes(now: Instant, generation: u64) -> SeekCoordinator {
        let mut seek = SeekCoordinator::default();
        assert_eq!(seek.seek_absolute(2760.0, 3600.0, now, generation), 2760.0);
        seek
    }

    #[test]
    fn a_retry_that_fires_late_lands_on_the_seek_made_while_it_waited() {
        let t0 = Instant::now();
        let mut recovery = PlaybackRecovery::default();
        assert_eq!(recovery.arm_retry(4, 2700.0, false, t0, 3), Some(1));
        let seek = a_seek_to_46_minutes(t0 + Duration::from_millis(200), 4);
        assert_eq!(seek.preview_target(), Some(2760.0));

        assert_eq!(
            take_due_retry(
                &recovery,
                4,
                t0 + Duration::from_secs(1),
                seek.preview_target()
            ),
            DueRetry::Fire {
                position_seconds: 2760.0
            },
            "a reopen at 45:00 throws away the seek the viewer just made"
        );
    }

    #[test]
    fn a_late_retry_reuses_the_queued_position_once_the_seek_is_retired() {
        let t0 = Instant::now();
        let mut recovery = PlaybackRecovery::default();
        assert_eq!(recovery.arm_retry(4, 2700.0, false, t0, 3), Some(1));
        let mut seek = a_seek_to_46_minutes(t0, 4);

        // The target never landed. Until the preview times out the coordinator
        // keeps answering for 46:00; once it stands down, nothing may resurrect
        // it for a reopen much later.
        assert!(seek.on_player_position(Some(2700.0), false, t0 + Duration::from_secs(7), 4));
        assert_eq!(seek.preview_target(), Some(2760.0));
        assert!(!seek.on_player_position(Some(2700.0), false, t0 + Duration::from_secs(8), 4));
        assert_eq!(seek.preview_target(), None);

        assert_eq!(
            take_due_retry(
                &recovery,
                4,
                t0 + Duration::from_secs(9),
                seek.preview_target()
            ),
            DueRetry::Fire {
                position_seconds: 2700.0
            }
        );
    }

    #[test]
    fn a_stale_or_held_retry_never_borrows_a_position_from_another_film() {
        let t0 = Instant::now();
        let mut recovery = PlaybackRecovery::default();
        assert_eq!(recovery.arm_retry(9, 2700.0, true, t0, 3), Some(1));
        let due = t0 + Duration::from_secs(1);

        // A seek on the incoming film: the whole record goes, target included.
        let other_film = a_seek_to_46_minutes(t0, 10);
        assert_eq!(
            take_due_retry(&recovery, 10, due, other_film.preview_target()),
            DueRetry::Stale
        );

        // Same film, no route: a hold spends nothing however much the viewer
        // seeks. Only the forced attempt past the cap picks their target up,
        // and only when the preview is still live (0.5 s old here).
        recovery.network_offline = true;
        let just_before_the_cap = due + RETRY_HOLD_LIMIT - Duration::from_millis(500);
        let live_seek = a_seek_to_46_minutes(just_before_the_cap, 9);
        assert_eq!(
            take_due_retry(&recovery, 9, due, live_seek.preview_target()),
            DueRetry::Hold
        );
        assert_eq!(
            take_due_retry(
                &recovery,
                9,
                due + RETRY_HOLD_LIMIT,
                live_seek.preview_target()
            ),
            DueRetry::Fire {
                position_seconds: 2760.0
            }
        );
    }

    #[test]
    fn a_drop_mid_seek_arms_holds_the_target_and_gives_it_up_once_it_lands() {
        let t0 = Instant::now();
        let mut seek = a_seek_to_46_minutes(t0, 4);
        // What the three drop branches hand `arm_retry`: the unlanded seek
        // beats the mirrored 45:00 the UI still shows.
        let armed_from = pick_retry_position(Some(2700.0), seek.preview_target());
        let mut recovery = PlaybackRecovery::default();
        assert_eq!(recovery.arm_retry(4, armed_from, false, t0, 3), Some(1));
        assert!(
            recovery.has_pending_position(4),
            "the reopen has to protect the target from transient zero readings"
        );
        assert_eq!(
            take_due_retry(
                &recovery,
                4,
                t0 + Duration::from_secs(1),
                seek.preview_target()
            ),
            DueRetry::Fire {
                position_seconds: 2760.0
            }
        );

        // The reopen landed at 46:00: the first reading near the target stands
        // the preview down, so a later drop resumes there instead of 45:00.
        assert!(!seek.on_player_position(Some(2759.4), false, t0 + Duration::from_secs(2), 4));
        assert_eq!(seek.preview_target(), None);
        assert_eq!(pick_retry_position(Some(2759.4), None), 2759.4);
    }

    #[test]
    fn source_reset_keeps_the_link_flag() {
        let mut recovery = PlaybackRecovery {
            network_offline: true,
            retries: 2,
            ..Default::default()
        };
        recovery.reset_for_new_source(5);
        assert!(
            recovery.network_offline,
            "switching films while offline must not unlock retries"
        );
        assert_eq!(recovery.retries, 0);
    }

    #[test]
    fn retry_after_seek_lands_on_the_target_not_the_stale_mirror() {
        // The stream died mid-seek: mpv released `time-pos` and the UI clock
        // still answers for the pre-seek position.
        assert_eq!(pick_retry_position(Some(42.0), Some(600.0)), 600.0);
        // The target already landed (or agrees with the mirror): keep the
        // fresher reading instead of snapping back.
        assert_eq!(pick_retry_position(Some(600.4), Some(600.0)), 600.4);
        // No unlanded seek: the mirrored chain wins.
        assert_eq!(pick_retry_position(Some(42.0), None), 42.0);
        // Nothing at all: restart from zero, like before.
        assert_eq!(pick_retry_position(None, None), 0.0);
        // A lost position with an unlanded seek: the target beats zero.
        assert_eq!(pick_retry_position(None, Some(120.0)), 120.0);
        // Garbage never goes negative into the reopen.
        assert_eq!(pick_retry_position(Some(-2.0), None), 0.0);
    }

    #[test]
    fn buffering_after_one_second_never_resets_retry_budget() {
        let t0 = Instant::now();
        let mut recovery = PlaybackRecovery {
            retries: 1,
            position_seconds: 600.0,
            source_generation: 3,
            retry_in_flight: true,
            ..Default::default()
        };

        recovery.on_file_loaded(3);
        assert!(!recovery.retry_in_flight);
        assert_eq!(recovery.retries, 1);

        // Repeat "play for 1 second, then buffer for 14 seconds" 20 times:
        // wall-clock elapsed time far exceeds 15 s, yet playback was never
        // healthy for 15 continuous seconds, so `retries` must stay armed.
        let mut now = t0;
        for _ in 0..20 {
            for _ in 0..11 {
                recovery.note_playback_health(now, true, false, false, false, false);
                now += Duration::from_millis(100);
            }
            for _ in 0..140 {
                recovery.note_playback_health(now, true, false, true, false, false);
                now += Duration::from_millis(100);
            }
            assert_eq!(recovery.retries, 1);
            assert_eq!(recovery.position_seconds, 600.0);
        }

        // Only 15 s of continuous healthy playback resets the retry budget.
        let mut stable = t0 + Duration::from_secs(400);
        recovery.note_playback_health(stable, true, false, false, false, false);
        stable += STABLE_PLAYBACK_RESET_WINDOW - Duration::from_millis(100);
        recovery.note_playback_health(stable, true, false, false, false, false);
        assert_eq!(recovery.retries, 1);
        stable += Duration::from_millis(100);
        recovery.note_playback_health(stable, true, false, false, false, false);
        assert_eq!(recovery.retries, 0);
        assert_eq!(recovery.position_seconds, 0.0);
    }

    #[test]
    fn duplicate_eof_and_racing_file_loaded_preserve_retry_budget() {
        let now = Instant::now();
        let mut recovery = PlaybackRecovery {
            retries: 1,
            retry_at: Some(now + Duration::from_secs(1)),
            position_seconds: 600.0,
            source_generation: 5,
            ..Default::default()
        };

        assert!(recovery.should_ignore_duplicate_eof(5));
        assert!(!recovery.should_ignore_duplicate_eof(6));

        // A FileLoaded racing past a queued retry for the same source clears
        // the pending timer but keeps `retries` until playback is stable.
        recovery.on_file_loaded(5);
        assert_eq!(recovery.retries, 1);
        assert!(recovery.retry_at.is_none());
        assert!(!recovery.retry_in_flight);

        // A fresh load with a newer generation resets the budget completely.
        recovery.on_file_loaded(6);
        assert_eq!(recovery.retries, 0);
        assert_eq!(recovery.source_generation, 6);
        assert_eq!(recovery.position_seconds, 0.0);
    }

    #[test]
    fn pause_pauses_health_clock_without_counting_pause_time() {
        let t0 = Instant::now();
        let mut recovery = PlaybackRecovery {
            retries: 2,
            position_seconds: 420.0,
            source_generation: 1,
            ..Default::default()
        };

        recovery.note_playback_health(t0, true, false, false, false, false);
        recovery.note_playback_health(
            t0 + Duration::from_secs(10),
            true,
            false,
            false,
            false,
            false,
        );
        // Paused for 30 s: resuming must not immediately reset `retries`.
        recovery.note_playback_health(
            t0 + Duration::from_secs(40),
            true,
            true,
            false,
            false,
            false,
        );
        recovery.note_playback_health(
            t0 + Duration::from_secs(41),
            true,
            false,
            false,
            false,
            false,
        );
        assert_eq!(recovery.retries, 2);
        // Five more seconds of actual playback reach the 15 s total.
        recovery.note_playback_health(
            t0 + Duration::from_secs(46),
            true,
            false,
            false,
            false,
            false,
        );
        assert_eq!(recovery.retries, 0);
    }

    #[test]
    fn transient_zero_position_during_retry_does_not_reset_or_fake_eof() {
        assert_eq!(
            effective_observed_position(Some(0.0), 0.0, 600.0, true),
            Some(600.0)
        );
        assert_eq!(
            effective_observed_position(None, 0.0, 600.0, true),
            Some(600.0)
        );
        assert_eq!(
            effective_observed_position(Some(601.2), 600.0, 600.0, true),
            Some(601.2)
        );
        assert_eq!(
            effective_observed_position(Some(0.0), 0.0, 600.0, false),
            None
        );

        assert!(should_suppress_position_reset(0.0, 600.0, true));
        assert!(should_suppress_position_reset(0.4, 600.0, true));
        assert!(!should_suppress_position_reset(600.0, 600.0, true));
        assert!(!should_suppress_position_reset(0.0, 600.0, false));
        assert!(!should_suppress_position_reset(0.0, 1.0, true));

        let recovery = PlaybackRecovery {
            retries: 1,
            retry_in_flight: true,
            position_seconds: 600.0,
            source_generation: 2,
            ..Default::default()
        };
        assert!(recovery.has_pending_position(2));
        assert!(!recovery.has_pending_position(3));
    }

    #[test]
    fn retry_position_stays_protected_briefly_after_file_loaded() {
        let t0 = Instant::now();
        let mut recovery = PlaybackRecovery {
            retries: 1,
            retry_in_flight: true,
            position_seconds: 600.0,
            source_generation: 4,
            ..Default::default()
        };
        recovery.on_file_loaded(4);
        assert!(recovery.has_pending_position(4));

        recovery.note_playback_health(t0, true, false, false, false, false);
        recovery.note_playback_health(
            t0 + Duration::from_millis(500),
            true,
            false,
            false,
            false,
            false,
        );
        assert!(recovery.has_pending_position(4));

        recovery.note_playback_health(
            t0 + Duration::from_secs(2),
            true,
            false,
            false,
            false,
            false,
        );
        assert!(!recovery.has_pending_position(4));
    }

    #[test]
    fn only_a_queued_retry_suppresses_an_eof_and_a_seek_never_earns_a_reset() {
        let mut recovery = PlaybackRecovery {
            retries: 1,
            retry_in_flight: true,
            position_seconds: 300.0,
            source_generation: 7,
            ..Default::default()
        };
        // The retry is being issued rather than waiting: an EOF now is new
        // information and has to reach the classifier instead of being swallowed.
        assert!(!recovery.should_ignore_duplicate_eof(7));
        recovery.retry_at = Some(Instant::now() + Duration::from_secs(2));
        assert!(recovery.should_ignore_duplicate_eof(7));

        // Seeking is not healthy playback: a player that only ever seeks may never
        // accumulate the stable window, so it cannot hand the retry budget back.
        let t0 = Instant::now();
        for step in 0..40_u64 {
            recovery.note_playback_health(
                t0 + Duration::from_secs(step),
                true,
                false,
                false,
                true,
                true,
            );
        }
        assert_eq!(recovery.retries, 1);
        assert_eq!(recovery.position_seconds, 300.0);
    }

    #[test]
    fn a_return_watch_arms_only_on_a_persisting_stall() {
        assert_eq!(
            return_watch_verdict(Duration::ZERO, false, 0),
            ReturnWatch::Waiting
        );
        assert_eq!(
            return_watch_verdict(Duration::from_secs(1), true, 1),
            ReturnWatch::Waiting,
            "the first paused-for-cache sample after a handover is the cache refilling"
        );
        assert_eq!(
            return_watch_verdict(Duration::from_secs(2), true, RETURN_WATCH_STALL_TICKS),
            ReturnWatch::Arm
        );
        assert_eq!(
            return_watch_verdict(RETURN_WATCH_WINDOW, true, 9),
            ReturnWatch::Expired,
            "a watch that outlives its window must not arm a reopen forever"
        );
    }

    #[test]
    fn a_loaded_file_concludes_the_return_watch_and_log_evidence() {
        let mut recovery = PlaybackRecovery::default();
        retry_pending(&mut recovery);
        recovery.route_return_watch = Some((Instant::now(), 1));
        recovery.last_transport_log_at = Some(Instant::now());
        recovery.on_file_loaded(recovery.source_generation);
        assert!(
            recovery.route_return_watch.is_none(),
            "the stream is up: nothing left to rescue"
        );
        assert!(
            recovery.last_transport_log_at.is_none(),
            "old log lines must not classify a much later failure"
        );
    }

    /// Puts the recovery into "a retry of this source is in flight" state.
    fn retry_pending(recovery: &mut PlaybackRecovery) {
        recovery.source_generation = 3;
        recovery.retry_in_flight = true;
        recovery.retries = 1;
    }
}
