//! Player polling: the 100 ms tick, its stall accounting and the handler wiring.
//!
//! The end-of-file/idle decisions live in `recovery`, the per-tick state sync in
//! `player_state` and the libmpv event handling in `events`.
use crate::MainWindow;
use crate::context::AppContext;
use crate::phash;
use adult_hub_player::Player;
use slint::{ComponentHandle, Timer, TimerMode};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

mod events;
mod link;
mod player_state;
mod recovery;

use events::handle_event;
use player_state::{
    PlaybackRecovery, ReturnWatch, SeekResumeTracker, StallTracker, observed_position,
    pick_retry_position, report_player_state, return_watch_verdict, schedule_automatic_retry,
};
use recovery::DropoutTracker;

const MAX_AUTOMATIC_RETRIES: u8 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StallCause {
    BufferLimitTooSmall,
    TransientBandwidthDrop,
    BandwidthDeficit,
    SeekOrReopenCost,
    DecodingIssue,
    WaitingForSource,
    Unknown,
}

impl StallCause {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::BufferLimitTooSmall => "BufferLimitTooSmall",
            Self::TransientBandwidthDrop => "TransientBandwidthDrop",
            Self::BandwidthDeficit => "BandwidthDeficit",
            Self::SeekOrReopenCost => "SeekOrReopenCost",
            Self::DecodingIssue => "DecodingIssue",
            Self::WaitingForSource => "WaitingForSource",
            Self::Unknown => "Unknown",
        }
    }
}

pub fn classify_stall_cause(
    start_time: Instant,
    last_seek_time: Option<Instant>,
    last_load_time: Option<Instant>,
    dropped_frames_diff: u64,
    stall_start_fw_bytes: u64,
    stall_start_cache_secs: f64,
    stall_start_video_bitrate: Option<f64>,
    stall_start_raw_input_rate: Option<f64>,
    current_input_rate: Option<f64>,
    active_profile: adult_hub_player::BufferProfile,
) -> StallCause {
    if let Some(seek_time) = last_seek_time
        && start_time.saturating_duration_since(seek_time) <= Duration::from_millis(4000)
    {
        StallCause::SeekOrReopenCost
    } else if let Some(load_time) = last_load_time
        && start_time.saturating_duration_since(load_time) <= Duration::from_millis(5000)
    {
        StallCause::SeekOrReopenCost
    } else if dropped_frames_diff >= 5 {
        StallCause::DecodingIssue
    } else {
        let max_bytes_limit: u64 = match active_profile {
            adult_hub_player::BufferProfile::FastStart => 48 * 1024 * 1024,
            adult_hub_player::BufferProfile::Standard => 160 * 1024 * 1024,
            adult_hub_player::BufferProfile::Large => 384 * 1024 * 1024,
            adult_hub_player::BufferProfile::LowMemory => 24 * 1024 * 1024,
        };
        if stall_start_fw_bytes >= (max_bytes_limit * 85 / 100) && stall_start_cache_secs < 8.0 {
            StallCause::BufferLimitTooSmall
        } else if let (Some(video_bitrate), Some(start_rate), Some(curr_rate)) = (
            stall_start_video_bitrate.filter(|&v| v > 0.0),
            stall_start_raw_input_rate,
            current_input_rate,
        ) {
            let start_bps = start_rate * 8.0;
            let curr_bps = curr_rate * 8.0;
            if start_bps < (video_bitrate * 0.8) && curr_bps < (video_bitrate * 0.8) {
                StallCause::BandwidthDeficit
            } else {
                StallCause::TransientBandwidthDrop
            }
        } else if stall_start_cache_secs <= 0.2 {
            StallCause::WaitingForSource
        } else {
            StallCause::Unknown
        }
    }
}

/// Mirrors the running download's status into the player panel.
fn sync_download_status(ui: &MainWindow, download_mgr: &crate::download::DownloadManager) {
    if let Some(task) = download_mgr.current_task() {
        let status = task
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let bytes = task.bytes_downloaded.load(Ordering::Relaxed);
        let total = task.total_bytes.load(Ordering::Relaxed);
        ui.set_download_can_pause(task.supports_range.load(Ordering::Relaxed));

        match status {
            crate::download::DownloadStatus::Idle => {
                if ui.get_download_status() != "idle" {
                    ui.set_download_status("idle".into());
                    ui.set_download_speed_text("".into());
                }
            }
            crate::download::DownloadStatus::Queued => {
                ui.set_download_status("queued".into());
                ui.set_download_item_id(task.item_id.clone().into());
                ui.set_download_title(task.item_title.clone().into());
                ui.set_download_indeterminate(true);
                ui.set_download_progress(0.0);
                ui.set_download_bytes_text("Waiting in queue…".into());
                ui.set_download_speed_text("".into());
            }
            crate::download::DownloadStatus::Preparing => {
                ui.set_download_status("preparing".into());
                ui.set_download_item_id(task.item_id.clone().into());
                ui.set_download_title(task.item_title.clone().into());
                ui.set_download_indeterminate(true);
                ui.set_download_progress(0.0);
                ui.set_download_bytes_text("Preparing video stream…".into());
                ui.set_download_speed_text("".into());
            }
            crate::download::DownloadStatus::Downloading => {
                ui.set_download_status("downloading".into());
                ui.set_download_item_id(task.item_id.clone().into());
                ui.set_download_title(task.item_title.clone().into());

                let (speed_bps, eta_opt) = download_mgr.sample_speed(bytes, total);
                let speed_str = crate::download::format_download_speed(speed_bps);
                let speed_display = match (speed_str.is_empty(), eta_opt) {
                    (false, Some(eta)) => format!("{speed_str} · {eta}"),
                    (false, None) => speed_str,
                    (true, _) => String::new(),
                };
                ui.set_download_speed_text(speed_display.into());

                if total > 0 {
                    let prog = (bytes as f32 / total as f32).clamp(0.0, 1.0);
                    ui.set_download_progress(prog);
                    ui.set_download_indeterminate(false);
                    let pct = (prog * 100.0).round() as u32;
                    let b_text = format!(
                        "{} ({}%)",
                        crate::download::format_download_bytes(bytes, total),
                        pct
                    );
                    ui.set_download_bytes_text(b_text.into());
                } else {
                    ui.set_download_progress(0.0);
                    ui.set_download_indeterminate(true);
                    ui.set_download_bytes_text(
                        format!(
                            "{} (unknown size)",
                            crate::download::format_download_bytes(bytes, 0)
                        )
                        .into(),
                    );
                }
            }
            crate::download::DownloadStatus::Paused => {
                ui.set_download_status("paused".into());
                ui.set_download_item_id(task.item_id.clone().into());
                ui.set_download_title(task.item_title.clone().into());
                ui.set_download_speed_text("Paused".into());
                if total > 0 {
                    let prog = (bytes as f32 / total as f32).clamp(0.0, 1.0);
                    ui.set_download_progress(prog);
                    ui.set_download_indeterminate(false);
                    let pct = (prog * 100.0).round() as u32;
                    ui.set_download_bytes_text(
                        format!(
                            "{} ({}% - Paused)",
                            crate::download::format_download_bytes(bytes, total),
                            pct
                        )
                        .into(),
                    );
                } else {
                    ui.set_download_bytes_text(
                        format!(
                            "{} (Paused)",
                            crate::download::format_download_bytes(bytes, 0)
                        )
                        .into(),
                    );
                }
            }
            crate::download::DownloadStatus::Completed { ref file_path, .. } => {
                if ui.get_download_status() != "completed" {
                    ui.set_download_status("completed".into());
                    ui.set_download_progress(1.0);
                    ui.set_download_indeterminate(false);
                    ui.set_download_speed_text("".into());
                    ui.set_download_file_path(file_path.to_string_lossy().to_string().into());
                    ui.set_download_bytes_text(
                        format!(
                            "Downloaded: {}",
                            crate::download::format_download_bytes(bytes, bytes)
                        )
                        .into(),
                    );
                }
            }
            crate::download::DownloadStatus::Error(ref err) => {
                if ui.get_download_status() != "error" {
                    ui.set_download_status("error".into());
                    ui.set_download_speed_text("".into());
                    ui.set_download_error_text(err.clone().into());
                }
            }
        }
    }
}

/// Builds the 100 ms poll tick. The counters it mutates live in the returned
/// closure, so the timer owns all of its state.
fn make_poll_tick(
    ui_weak: slint::Weak<MainWindow>,
    player: Option<Arc<Player>>,
    rep: Arc<crate::reporter::PlaybackReporter>,
    sctrl: Arc<crate::session::PlaybackSessionController>,
    cur_item: Arc<std::sync::Mutex<Option<adult_hub_client::TvItem>>>,
    phash_ref: Arc<phash::PhashCoordinator>,
    download_mgr: Arc<crate::download::DownloadManager>,
    ctx_handle: AppContext,
    frame_pending: Arc<AtomicBool>,
) -> impl FnMut() + 'static {
    let mut tick: u64 = 0;
    let mut recovery = PlaybackRecovery::default();
    let mut stall_tracker = StallTracker::default();
    let mut seek_tracker = SeekResumeTracker::default();
    let mut dropouts = DropoutTracker::default();
    let mut toast_ticks: u32 = 0;
    let mut last_queue_signature = String::new();
    let mut last_history_signature = String::new();
    let mut link_tracker = link::LinkTracker::default();
    let mut route_probe: Option<link::RouteProbe> = None;
    move || {
        let Some(ui) = ui_weak.upgrade() else { return };
        if frame_pending.swap(false, Ordering::AcqRel) {
            ui.window().request_redraw();
        }
        let Some(player) = &player else { return };

        for event in player.events().try_iter() {
            handle_event(&ui, player, event, &ctx_handle, &mut recovery);
        }

        // The network-change watch rides this same tick (~once a second); no
        // second loop. A handover keeps the bound session: the retry below
        // reopens the remembered request with its headers, only the route
        // under it moved.
        if tick % 10 == 0 && ui.get_has_active_media() {
            let target = ctx_handle
                .session
                .identity()
                .and_then(|identity| link::route_target(&identity.server_url));
            match target {
                Some(target) => {
                    let probe = route_probe.get_or_insert_with(|| link::RouteProbe::new(&target));
                    if probe.target() != target.as_str() {
                        // Server change: the old route says nothing about the
                        // new endpoint's link, and a retry armed for the old
                        // session would reopen it with stale credentials.
                        *probe = link::RouteProbe::new(&target);
                        link_tracker = link::LinkTracker::default();
                        recovery.network_offline = false;
                        recovery.route_return_watch = None;
                    }
                    let now = Instant::now();
                    if let Some(outcome) = probe.sample(now) {
                        let signal = link_tracker.observe(outcome, now);
                        if let Some(offline) = link_tracker.is_offline() {
                            // Mirror the link state on every sample, cooldown or
                            // not: a `Returned` suppressed by the signal cooldown
                            // still has to release the retry hold that `Lost`
                            // applied. Signals are rate limited, state is not.
                            recovery.network_offline = offline;
                        }
                        match signal {
                            link::LinkSignal::Lost => crate::log_debug(
                                "playback: route to the server is gone, holding retries",
                            ),
                            link::LinkSignal::Returned => {
                                crate::log_debug(&format!(
                                    "playback: network changed to a new route (epoch {}), kept the bound session",
                                    link_tracker.epoch()
                                ));
                                // A handover either unstalls the stream on its own
                                // or black-holes it without ever emitting an mpv
                                // error. One property read at the instant of the
                                // signal caught neither reliably, so watch for a
                                // while and arm the rescue only on a stall that
                                // persists. (A queued retry needs no arming:
                                // clearing the offline hold above fires it on this
                                // tick through `take_due_retry`.)
                                recovery.route_return_watch = Some((now, 0));
                            }
                            link::LinkSignal::None => {}
                        }
                        if let Some((armed_at, stalls)) = recovery.route_return_watch.take() {
                            // `cache-pause` stalls show up as `paused-for-cache`
                            // while the viewer's own pause stays in `pause`; only
                            // the cache stall is the network's doing. A viewer who
                            // paused deliberately is left alone.
                            let stalled =
                                player.get_string("paused-for-cache").as_deref() == Some("yes");
                            let streak = if stalled { stalls.saturating_add(1) } else { 0 };
                            match return_watch_verdict(armed_at.elapsed(), stalled, streak) {
                                ReturnWatch::Waiting => {
                                    recovery.route_return_watch = Some((armed_at, streak));
                                }
                                ReturnWatch::Expired => crate::log_debug(
                                    "playback: the stream survived the route change, no rescue armed",
                                ),
                                ReturnWatch::Arm => {
                                    if recovery.retry_at.is_none()
                                        && !recovery.retry_in_flight
                                        && ui.get_player_media_loaded()
                                        && !ui.get_is_switching_movie()
                                        && !player.is_paused()
                                    {
                                        // The retry reopens the position the viewer
                                        // is owed: an unlanded seek beats the stale
                                        // mirror.
                                        let pending_seek = ctx_handle
                                            .playback
                                            .seek
                                            .lock()
                                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                                            .preview_target();
                                        let position = pick_retry_position(
                                            observed_position(player, &ui, &recovery),
                                            pending_seek,
                                        );
                                        if !schedule_automatic_retry(
                                            &ui,
                                            player,
                                            &mut recovery,
                                            "network changed",
                                            position,
                                        ) {
                                            // Budget exhausted with the stream still
                                            // stalled: surface the failure instead
                                            // of spinning on the buffering panel.
                                            recovery.retry_at = None;
                                            recovery.retry_in_flight = false;
                                            ui.set_player_state("failed".into());
                                            crate::diagnostics::GLOBAL_LOG.e(
                                            "Player",
                                            "Link returned but the stream stayed stalled; retry budget exhausted",
                                        );
                                            crate::playback::show_playback_error(
                                                &ui,
                                                "Playback stopped after the network change",
                                                "The stream never resumed on the new route. \
                                             Retry to resume from the last position.",
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                None => {
                    // Signed out (or no nameable endpoint): drop the watch and
                    // every verdict it held, so the next session starts from a
                    // clean baseline instead of inheriting a stale offline
                    // flag or a retry armed for another server.
                    if route_probe.take().is_some() {
                        link_tracker = link::LinkTracker::default();
                        recovery.network_offline = false;
                        recovery.route_return_watch = None;
                    }
                }
            }
        }

        // Stall guard: mpv accepted the load request but never reported the
        // file loaded (e.g. its video output failed to initialise). Surface a
        // failure instead of spinning on "Opening media stream…" forever.
        if ui.get_player_state() == "loading" && !ui.get_player_media_loaded() {
            let stalled = match recovery.load_requested_at {
                Some(since) => since.elapsed() >= Duration::from_secs(30),
                None => {
                    recovery.load_requested_at = Some(Instant::now());
                    false
                }
            };
            if stalled {
                crate::log_debug(
                    "playback: stalled 30s in loading without FileLoaded, stopping mpv",
                );
                recovery.load_requested_at = None;
                recovery.retry_in_flight = false;
                recovery.retry_at = None;
                let _ = player.stop();
                ui.set_player_state("failed".into());
                crate::diagnostics::GLOBAL_LOG
                    .e("Player", "Load stalled: mpv never reported the file loaded");
                crate::playback::show_playback_error(
                    &ui,
                    "The player did not start playback within 30 seconds",
                    "mpv accepted the file but never loaded it. Its video output may have \
                     failed to initialise; try the other renderer in Settings.",
                );
            }
        } else {
            recovery.load_requested_at = None;
        }

        // Toast auto-dismissal after 4 seconds (40 ticks @ 100ms) for notifications without action button
        if ui.get_toast_visible() && ui.get_toast_action_text().is_empty() {
            toast_ticks += 1;
            if toast_ticks >= 40 {
                ui.set_toast_visible(false);
                toast_ticks = 0;
            }
        } else {
            toast_ticks = 0;
        }

        sync_download_status(&ui, &download_mgr);

        // Periodic sync of download queue and history (every 500ms / 5 ticks)
        if tick % 5 == 0 {
            let queued = download_mgr.queued_tasks();
            if ui.get_download_queue_count() != queued.len() as i32 {
                ui.set_download_queue_count(queued.len() as i32);
            }
            // Rebuilding the models notifies the UI layer; skip the work while
            // the queued item ids are unchanged (the queue is usually empty).
            let queue_signature = queued
                .iter()
                .map(|t| t.item_id.as_str())
                .collect::<Vec<_>>()
                .join("\u{1}");
            if queue_signature != last_queue_signature {
                last_queue_signature = queue_signature;
                let queue_entries: Vec<crate::DownloadQueueEntry> = queued
                    .into_iter()
                    .map(|t| crate::DownloadQueueEntry {
                        item_id: t.item_id.clone().into(),
                        title: t.item_title.clone().into(),
                        status_text: "Waiting".into(),
                    })
                    .collect();
                ui.set_download_queue(
                    std::rc::Rc::new(slint::VecModel::from(queue_entries)).into(),
                );
            }

            let history = download_mgr.history_items();
            let history_signature = history
                .iter()
                .map(|h| format!("{}\u{1}{}", h.item_id, h.file_size_bytes))
                .collect::<Vec<_>>()
                .join("\u{1}");
            if history_signature != last_history_signature {
                last_history_signature = history_signature;
                let history_entries: Vec<crate::DownloadHistoryEntry> = history
                    .into_iter()
                    .map(|h| crate::DownloadHistoryEntry {
                        item_id: h.item_id.into(),
                        title: h.title.into(),
                        file_path: h.file_path.to_string_lossy().to_string().into(),
                        size_text: crate::download::format_download_bytes(
                            h.file_size_bytes,
                            h.file_size_bytes,
                        )
                        .into(),
                    })
                    .collect();
                ui.set_download_history(
                    std::rc::Rc::new(slint::VecModel::from(history_entries)).into(),
                );
            }
        }

        let seek_preview_active =
            crate::handlers::controls::poll_pending_seek(&ui, player, &ctx_handle);
        let idle = report_player_state(
            &ui,
            player,
            &ctx_handle,
            &mut tick,
            &mut recovery,
            &mut stall_tracker,
            &mut seek_tracker,
            &mut dropouts,
            seek_preview_active,
        );

        // Update pHash video matching status in player overlay
        if tick % 5 == 0 {
            if let Some(item) = cur_item
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
            {
                if let Some(vid) = phash::adult_hub_video_id(item) {
                    if let Some(st) = phash_ref.get_status(&vid) {
                        ui.set_phash_status_text(st.message.into());
                    } else {
                        ui.set_phash_status_text("".into());
                    }
                } else {
                    ui.set_phash_status_text("".into());
                }
            } else {
                ui.set_phash_status_text("".into());
            }
        }

        // Periodic progress checkpoint and reporting every ~10 seconds (~100 ticks at 100ms)
        if tick % 100 == 0 && !idle {
            let preview = ctx_handle
                .playback
                .seek
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .preview_target();
            rep.tick_periodic();
            // While the incoming film is still resolving, mpv plays the outgoing one, so
            // its `time-pos` is not this item's position. Saving it would move the wrong
            // film's clock onto the title the viewer has only just started.
            if let Some(position) = crate::playback::creditable_position(
                ui.get_player_media_loaded(),
                preview,
                player.position(),
            ) {
                let pos_ms = (position.max(0.0) * 1000.0) as u64;
                let dur_ms = (player.duration().unwrap_or(0.0).max(0.0) * 1000.0) as u64;
                if let Some(item) = cur_item
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .as_ref()
                {
                    sctrl.checkpoint_progress(item, pos_ms, dur_ms, false);
                    rep.report_api_progress(&item.id, pos_ms, dur_ms, false);
                }
            }
        }
    }
}

pub fn install_polling(ui: &MainWindow, ctx: &AppContext, frame_pending: Arc<AtomicBool>) -> Timer {
    let timer = Timer::default();
    let tick = make_poll_tick(
        ui.as_weak(),
        ctx.player.clone(),
        ctx.reporter.clone(),
        ctx.session_ctrl.clone(),
        ctx.playback.current_playing_item.clone(),
        ctx.phash_coord.clone(),
        ctx.download_manager.clone(),
        ctx.clone(),
        frame_pending,
    );
    timer.start(TimerMode::Repeated, Duration::from_millis(100), tick);
    // Slint timers stop when their handle is dropped. Return it so the caller
    // can keep polling alive for the lifetime of the window.
    timer
}

#[cfg(test)]
mod tests {
    use super::*;
    use adult_hub_player::BufferProfile;
    use std::time::{Duration, Instant};

    #[test]
    fn test_classify_stall_cause_seek_reopen() {
        let now = Instant::now();
        let seek_time = now - Duration::from_millis(2000);
        let cause = classify_stall_cause(
            now,
            Some(seek_time),
            None,
            0,
            0,
            0.0,
            Some(20_000_000.0),
            Some(15_000_000.0),
            Some(15_000_000.0),
            BufferProfile::Standard,
        );
        assert_eq!(cause, StallCause::SeekOrReopenCost);

        let load_time = now - Duration::from_millis(3000);
        let cause_load = classify_stall_cause(
            now,
            None,
            Some(load_time),
            0,
            0,
            0.0,
            Some(20_000_000.0),
            Some(15_000_000.0),
            Some(15_000_000.0),
            BufferProfile::Standard,
        );
        assert_eq!(cause_load, StallCause::SeekOrReopenCost);
    }

    #[test]
    fn test_classify_stall_cause_decoding_issue() {
        let now = Instant::now();
        let cause = classify_stall_cause(
            now,
            None,
            None,
            7, // 7 dropped frames >= 5
            0,
            10.0,
            Some(20_000_000.0),
            Some(25_000_000.0),
            Some(25_000_000.0),
            BufferProfile::Standard,
        );
        assert_eq!(cause, StallCause::DecodingIssue);
    }

    #[test]
    fn test_classify_stall_cause_buffer_limit_too_small() {
        let now = Instant::now();
        // Standard limit: 160 MB. 85% is 136 MB. 140 MB >= 85%, cache_secs 5.0 < 8.0s
        let bytes = 140 * 1024 * 1024;
        let cause = classify_stall_cause(
            now,
            None,
            None,
            0,
            bytes,
            5.0,
            Some(30_000_000.0),
            Some(35_000_000.0),
            Some(35_000_000.0),
            BufferProfile::Standard,
        );
        assert_eq!(cause, StallCause::BufferLimitTooSmall);
    }

    #[test]
    fn test_classify_stall_cause_bandwidth_deficit() {
        let now = Instant::now();
        // 25 Mbps video bitrate, download rate is only 1 MB/s (8 Mbps) < 0.8 * 25 Mbps (20 Mbps)
        let cause = classify_stall_cause(
            now,
            None,
            None,
            0,
            10 * 1024 * 1024,
            2.0,
            Some(25_000_000.0),
            Some(1_000_000.0), // 8 Mbps raw input rate
            Some(1_000_000.0),
            BufferProfile::Standard,
        );
        assert_eq!(cause, StallCause::BandwidthDeficit);
    }

    #[test]
    fn test_classify_stall_cause_transient_drop() {
        let now = Instant::now();
        // Video bitrate is 10 Mbps, normal input rate was 15 Mbps, current input rate recovered to 12 Mbps
        let cause = classify_stall_cause(
            now,
            None,
            None,
            0,
            10 * 1024 * 1024,
            3.0,
            Some(10_000_000.0),
            Some(1_875_000.0), // 15 Mbps
            Some(1_500_000.0), // 12 Mbps
            BufferProfile::Standard,
        );
        assert_eq!(cause, StallCause::TransientBandwidthDrop);
    }

    #[test]
    fn test_classify_stall_cause_missing_bandwidth_does_not_claim_deficit() {
        let now = Instant::now();
        // When download speed is not measured (None), it must NOT classify as BandwidthDeficit!
        let cause_starved = classify_stall_cause(
            now,
            None,
            None,
            0,
            0,
            0.0, // Cache starved
            Some(28_000_000.0),
            None, // dl_rate N/A
            None,
            BufferProfile::Standard,
        );
        assert_eq!(cause_starved, StallCause::WaitingForSource);

        let cause_unknown = classify_stall_cause(
            now,
            None,
            None,
            0,
            5 * 1024 * 1024,
            2.5, // Non-empty cache
            Some(28_000_000.0),
            None, // dl_rate N/A
            None,
            BufferProfile::Standard,
        );
        assert_eq!(cause_unknown, StallCause::Unknown);
    }
}
