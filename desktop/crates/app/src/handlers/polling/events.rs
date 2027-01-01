//! libmpv event handling: load success, end of file (verified end vs a dropped
//! stream), decode fallbacks and the end-of-movie transition.
use super::player_state::{
    PlaybackRecovery, observed_duration, observed_position, pick_retry_position,
    schedule_automatic_retry,
};
use super::recovery::{
    PlaybackObservation, PlaybackVerdict, classify_playback_observation, seek_is_in_flight,
};
use crate::MainWindow;
use crate::playback::{format_time, show_error, show_playback_error, update_texture_size};
use adult_hub_player::{Player, PlayerEvent};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Instant;

/// What the end of a confirmed movie does next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EndOfMovieAction {
    /// Autoplay is on: switch to the next contextual title.
    PlayNext,
    /// Autoplay is off: park on the end screen with the finished title still
    /// selected, so Replay / Play Next stay available.
    ShowFinished,
}

/// The end-of-movie transition: a confirmed end advances to the next title only
/// when the user enabled autoplay.
fn end_of_movie_action(autoplay_active: bool) -> EndOfMovieAction {
    if autoplay_active {
        EndOfMovieAction::PlayNext
    } else {
        EndOfMovieAction::ShowFinished
    }
}

pub(super) fn handle_event(
    ui: &MainWindow,
    player: &Player,
    event: PlayerEvent,
    ctx: &crate::context::AppContext,
    recovery: &mut PlaybackRecovery,
) {
    let reporter = &ctx.reporter;
    let session_ctrl = &ctx.session_ctrl;
    let current_item = &ctx.playback.current_playing_item;
    let hwdec_active = &ctx.playback.hwdec_active;
    let local_store = &ctx.local_store;
    let phash_coord = &ctx.phash_coord;
    let pending_resume = &ctx.playback.pending_resume_position;
    match event {
        PlayerEvent::FileLoaded { width, height } => {
            // The pause signal has to be read before `on_file_loaded` clears
            // the retry flags.
            let retry_paused = recovery.retry_in_flight && recovery.paused;
            recovery.on_file_loaded(player.load_generation());
            ui.set_player_media_loaded(true);
            if ui.get_software_ui_renderer() && ui.get_is_switching_movie() {
                ui.set_is_switching_movie(false);
            }
            crate::log_debug(&format!(
                "playback: FileLoaded {width:?}x{height:?}, retry_in_flight={}",
                recovery.retry_in_flight
            ));
            if file_loaded_pause(&ui.get_player_state(), player.is_paused(), retry_paused) {
                let _ = player.set_pause(true);
                ui.set_player_state("paused".into());
                ui.set_playing(false);
            } else {
                let _ = player.set_pause(false);
                ui.set_player_state("playing".into());
                ui.set_playing(true);
            }
            ui.set_playback_ended_visible(false);
            ui.set_autoplay_countdown_sec(0);
            update_texture_size(ui, width, height);

            // Enforce pending resume position if libmpv did not seek automatically on loadfile
            let resume_target = pending_resume
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(target_sec) = resume_target {
                if target_sec > 0.0 {
                    let cur_sec = player.position().unwrap_or(0.0);
                    if (cur_sec - target_sec).abs() > 1.5 {
                        let _ = player.seek_absolute(target_sec);
                    }
                    ui.set_position(target_sec as f32);
                    ui.set_position_text(format_time(target_sec).into());
                }
            }

            let name = player
                .get_string("filename")
                .and_then(|path| {
                    Path::new(&path)
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                })
                .unwrap_or_else(|| "media".to_owned());
            crate::diagnostics::GLOBAL_LOG.i("Player", &format!("Loaded filename: {name}"));
            ui.set_status(format!("Loaded: {name}").into());
            ui.set_status_color(slint::Color::from_rgb_u8(140, 200, 160));
            ui.set_playing(!player.is_paused());

            let current_item = current_item
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            ui.set_player_title(
                current_item
                    .as_ref()
                    .map(crate::catalog::display_title)
                    .unwrap_or(name)
                    .into(),
            );
            let dur_ms = (player.duration().unwrap_or(0.0) * 1000.0).max(0.0) as u64;
            if dur_ms > 0 {
                if let Some(item) = current_item.as_ref() {
                    let phash_enabled = local_store
                        .get_setting("phash_on_playback")
                        .ok()
                        .flatten()
                        .map(|v| v == "true" || v == "1")
                        .unwrap_or(false);
                    if phash_enabled && (item.source_provider.is_some() || item.is_telegram()) {
                        phash_coord.enqueue_generation(item, Some(dur_ms));
                    }
                }
            }
        }
        PlayerEvent::VideoReconfig { width, height } => {
            update_texture_size(ui, width, height);
        }
        PlayerEvent::EndFile { eof, error } => {
            crate::log_debug(&format!(
                "playback: EndFile eof={eof} error={}",
                error.as_deref().unwrap_or("none")
            ));
            ui.set_playing(false);
            if let Some(error) = error {
                crate::diagnostics::GLOBAL_LOG.e("Player", &format!("Playback error: {error}"));
                let err_lower = error.to_lowercase();
                let is_hwdec_err = err_lower.contains("hwdec")
                    || err_lower.contains("decode")
                    || err_lower.contains("codec")
                    || err_lower.contains("hardware");

                if hwdec_active.load(Ordering::SeqCst) && is_hwdec_err {
                    *recovery = PlaybackRecovery::default();
                    hwdec_active.store(false, Ordering::SeqCst);
                    let _ = player.set_hwdec("no");
                    ui.set_hwdec_active(false);
                    ui.set_player_state("loading".into());
                    ui.set_player_loading_message(
                        "Hardware decode failed; retrying with software decode…".into(),
                    );
                    ui.set_status(
                        "Hardware decode failed; retrying with software decode...".into(),
                    );
                    ui.set_status_color(slint::Color::from_rgb_u8(255, 180, 100));

                    if let Some(item) = current_item
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone()
                    {
                        crate::playback::start_item_playback_ctx(ui, ctx, item);
                        return;
                    } else {
                        // Direct URLs and local files have no catalog item to
                        // resolve again. Retry the remembered libmpv request
                        // after disabling hardware decode so original headers
                        // and the current playback position are preserved.
                        let position = player
                            .position()
                            .filter(|position| position.is_finite() && *position > 0.0)
                            .unwrap_or(ui.get_position() as f64)
                            .max(0.0);
                        recovery.reset_for_new_source(player.load_generation());
                        recovery.retry_in_flight = true;
                        recovery.position_seconds = position;
                        if let Err(retry_error) = player.retry_current_at(position) {
                            recovery.retry_in_flight = false;
                            show_error(
                                ui,
                                format!("Software decode retry could not start: {retry_error}"),
                            );
                        }
                        return;
                    }
                }

                if player.stream_credentials_changed() || is_transient_network_error(&error) {
                    if !transport_retry_allowed(
                        ui.get_is_switching_movie(),
                        ui.get_player_media_loaded(),
                    ) {
                        // The load command for the incoming film already bumped
                        // the generation, so this error can only be the
                        // outgoing film's teardown racing the switch. Retrying
                        // it here would reopen the incoming film at the
                        // outgoing position and spend the budget the new film
                        // still needs; the switch checkpointed it, so drop the
                        // event like the EOF branch drops the outgoing EOF. A
                        // genuinely failing incoming load is surfaced by the
                        // stalled-loading guard.
                        crate::log_debug(
                            "playback: transport error for the outgoing film during a switch, ignored",
                        );
                        return;
                    }
                    let pending_seek = ctx
                        .playback
                        .seek
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .preview_target();
                    let position =
                        pick_retry_position(observed_position(player, ui, recovery), pending_seek);
                    if schedule_automatic_retry(
                        ui,
                        player,
                        recovery,
                        "transient network error",
                        position,
                    ) {
                        return;
                    }
                }

                recovery.retry_at = None;
                recovery.retry_in_flight = false;
                ui.set_player_state("failed".into());
                ui.set_player_error_message(format!("Playback error: {error}").into());
                show_error(ui, format!("Playback error: {error}"));
            } else if eof {
                // mpv reports EOF whenever its demuxer stops reading, and a
                // seek that reopens a stream and gets a short response looks
                // exactly like the end of the movie. Only advance when the
                // position agrees with the duration.
                //
                // A film switch clears `player_media_loaded` before the incoming
                // source resolves, and the outgoing file's EOF can still be in
                // libmpv's queue when that happens. By then the current item is
                // the incoming film, so this branch would credit it with the
                // outgoing end position, mark it watched and skip past it, or
                // retry the outgoing source behind the switch. The switch already
                // checkpointed the outgoing item, so the read is dropped here, as
                // `report_player_state` drops it.
                if !ui.get_player_media_loaded() {
                    crate::log_debug(
                        "playback: EOF for the outgoing film during a switch, ignored",
                    );
                    return;
                }
                if recovery.should_ignore_duplicate_eof(player.load_generation()) {
                    crate::log_debug(
                        "playback: duplicate EOF while automatic retry is queued, ignored",
                    );
                    return;
                }
                let observation = PlaybackObservation {
                    idle_active: false,
                    eof_reached: true,
                    position: observed_position(player, ui, recovery),
                    duration: observed_duration(player, ui),
                    seek_in_flight: seek_is_in_flight(player.last_seek_time(), Instant::now()),
                    idle_ticks: 0,
                    generation_stable_ticks: 0,
                };
                match classify_playback_observation(observation) {
                    PlaybackVerdict::Ended => {
                        *recovery = PlaybackRecovery::default();
                        crate::diagnostics::GLOBAL_LOG.i("Player", "Playback completed EOF");
                        let pos_ms = (observation.position.unwrap_or(0.0) * 1000.0).max(0.0) as u64;
                        let dur_ms = (player.duration().unwrap_or(0.0) * 1000.0).max(0.0) as u64;
                        let action = end_of_movie_action(
                            ctx.playback.autoplay_active.load(Ordering::SeqCst),
                        );
                        // The finished item is consumed only when the next title
                        // loads; otherwise it has to stay selected so Replay can
                        // start it again.
                        let finished_item = {
                            let mut current = current_item
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            match action {
                                EndOfMovieAction::PlayNext => current.take(),
                                EndOfMovieAction::ShowFinished => current.clone(),
                            }
                        };
                        if let Some(ref item) = finished_item {
                            let is_completed =
                                crate::session::PlaybackSessionController::is_playback_completed(
                                    pos_ms, dur_ms, true,
                                );
                            session_ctrl.checkpoint_progress(item, pos_ms, dur_ms, is_completed);
                            reporter.report_api_progress(&item.id, pos_ms, dur_ms, is_completed);
                            // End of the session: one quality report from what
                            // the player measured, never a periodic one.
                            crate::playback::report_session_quality(
                                reporter,
                                &player.stats(),
                                &ctx.playback_quality_sink(),
                            );
                        }

                        ui.set_playback_ended_visible(false);
                        ui.set_autoplay_countdown_sec(0);

                        match action {
                            // User requirement: automatically play the next
                            // contextual video instead of asking.
                            EndOfMovieAction::PlayNext => ui.invoke_play_next(),
                            EndOfMovieAction::ShowFinished => {
                                crate::playback::show_finished_playback(ui, Some(player));
                            }
                        }
                    }
                    PlaybackVerdict::Undecided => {
                        // A seek is still settling: mpv unloaded the old
                        // demuxer. The poll tick decides once the window closes.
                        crate::log_debug(
                            "playback: EOF while a seek settles, leaving it to the poll tick",
                        );
                    }
                    PlaybackVerdict::Dropped => {
                        let position = observation.position.unwrap_or(0.0);
                        crate::diagnostics::GLOBAL_LOG.w(
                            "Player",
                            &format!(
                                "Stream ended at {position:.1}s of {:.1}s; retrying instead of advancing",
                                observation.duration.unwrap_or(0.0)
                            ),
                        );
                        if !schedule_automatic_retry(
                            ui,
                            player,
                            recovery,
                            "stream ended early",
                            position,
                        ) {
                            recovery.retry_at = None;
                            recovery.retry_in_flight = false;
                            ui.set_player_state("failed".into());
                            show_playback_error(
                                ui,
                                "Video stream ended before the end of the movie",
                                "The connection delivered only part of the file. Retry to resume \
                                 from the last position.",
                            );
                        }
                    }
                }
            } else {
                recovery.retry_at = None;
                recovery.retry_in_flight = false;
                let seek_at = player.last_seek_time();
                if seek_is_in_flight(seek_at, Instant::now())
                    && seek_at
                        .zip(player.last_load_time())
                        .is_some_and(|(seek, load)| load >= seek)
                {
                    // Reopening with fresh credentials stops the outgoing mpv file.
                    return;
                }
                // Software UI mode plays into mpv's own window; closing that
                // window is a clean non-EOF stop the main UI cannot see any
                // other way. Bring the application to the same consistent
                // stopped state as navigating away from the player.
                if ui.get_software_ui_renderer() && ui.get_player_media_loaded() {
                    crate::playback::stop_active_playback_for_navigation(
                        ui,
                        Some(player),
                        reporter,
                        session_ctrl,
                        current_item,
                        Some(&ctx.playback_quality_sink()),
                        Some(&ctx.playback.seek),
                    );
                    ui.set_status("Video window closed".into());
                    ui.set_status_color(slint::Color::from_rgb_u8(158, 158, 158));
                }
            }
        }
        PlayerEvent::LogMessage {
            level,
            prefix,
            text,
        } => {
            let message = format!("{prefix}: {text}");
            if matches!(level.as_str(), "fatal" | "error") {
                log::error!(target: "libmpv", "{message}");
            } else {
                log::warn!(target: "libmpv", "{message}");
            }
        }
        PlayerEvent::Shutdown => {
            crate::log_debug("playback: mpv sent Shutdown event");
        }
    }
}

/// Whether a transport error may arm an automatic retry at all.
///
/// While a movie switch is in flight and the incoming source has not loaded,
/// any error can only belong to the outgoing film's teardown, and retrying it
/// would hijack the incoming film (wrong position, spent budget, a second
/// reopen racing the switch's own load). Every other state keeps the
/// established behavior.
fn transport_retry_allowed(is_switching_movie: bool, media_loaded: bool) -> bool {
    !is_switching_movie || media_loaded
}

/// Whether the FileLoaded handler must hand the pause back to the viewer.
/// The panel state was overwritten to "loading" when the retry was armed, so
/// a pause captured before the reopen has to survive until the new demuxer
/// actually applied it — unless the viewer explicitly resumed meanwhile.
fn file_loaded_pause(panel_state: &str, player_paused: bool, retry_paused: bool) -> bool {
    panel_state == "paused" || player_paused || (retry_paused && panel_state != "playing")
}

fn is_transient_network_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    if [
        "timed out",
        "timeout",
        "connection reset",
        "connection refused",
        "network is unreachable",
        "network unreachable",
        "no route to host",
        "host is unreachable",
        "temporarily unavailable",
        "temporary failure",
        "resource temporarily unavailable",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return true;
    }

    if !(lower.contains("http") || lower.contains("status") || lower.contains("server")) {
        return false;
    }

    lower
        .split(|character: char| !character.is_ascii_digit())
        .filter_map(|part| part.parse::<u16>().ok())
        .any(|status| status == 408 || status == 429 || (500..=599).contains(&status))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ended_advances_only_with_autoplay() {
        // Autoplay off: the finished title stays on screen with Replay / Play
        // Next instead of silently switching to the next movie.
        assert_eq!(end_of_movie_action(false), EndOfMovieAction::ShowFinished);
        // Autoplay on: the long-standing behaviour, advance automatically.
        assert_eq!(end_of_movie_action(true), EndOfMovieAction::PlayNext);
    }

    #[test]
    fn stale_transport_error_during_a_movie_switch_never_retries_the_new_film() {
        // An error while a film is playing on screen arms the retry as before.
        assert!(transport_retry_allowed(false, true));
        // So does an error while the very first open is still in flight.
        assert!(transport_retry_allowed(false, false));
        // Mid-switch, before the incoming film loaded, every error belongs to
        // the outgoing teardown: the retry would reopen the incoming URL at
        // the outgoing position and spend the budget the new film needs.
        assert!(!transport_retry_allowed(true, false));
        // Once the switch landed, errors are about the live film again.
        assert!(transport_retry_allowed(true, true));
    }

    #[test]
    fn a_paused_stream_stays_paused_across_the_retry_reopen() {
        // The retry armed while the viewer was paused: the panel was flipped
        // to "loading", so FileLoaded has to hand the pause back even before
        // the property read shows it.
        assert!(file_loaded_pause("loading", false, true));
        // The restored pause already visible on the property stands on its own.
        assert!(file_loaded_pause("loading", true, false));
        // A viewer who resumed during the load wins over the captured pause.
        assert!(!file_loaded_pause("playing", false, true));
        // A manual pause issued while loading.
        assert!(file_loaded_pause("paused", false, false));
        // An unpaused retry keeps resuming playback exactly as before.
        assert!(!file_loaded_pause("loading", false, false));
    }
}
