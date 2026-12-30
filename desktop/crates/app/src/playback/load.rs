//! Loading a resolved media input into mpv, and stopping it again.

use crate::MainWindow;
use crate::reporter::PlaybackReporter;
use crate::session::PlaybackSessionController;
use adult_hub_client::TvItem;
use adult_hub_player::Player;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;

use super::SeekCoordinator;
use super::errors::show_error;
use super::text::resolve_media_input;

pub fn load_media(ui: &MainWindow, player: &Player, input: &str, headers: &[String]) {
    let path = resolve_media_input(input);
    reset_playback_speed(ui, player);
    ui.set_player_controls_visible(true);
    ui.set_player_more_controls_visible(false);
    ui.set_player_volume_flyout_open(false);
    ui.set_download_panel_open(false);
    ui.set_player_has_quality_alternatives(false);
    ui.set_player_quality_panel_open(false);
    ui.set_player_quality_subpage_open(false);
    ui.set_player_selected_quality_id("original".into());
    ui.set_player_selected_quality_label("Original".into());
    ui.set_player_quality_options(slint::ModelRc::default());
    ui.set_player_media_loaded(false);
    ui.set_player_title(
        Path::new(&path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "Media".to_owned())
            .into(),
    );
    ui.set_player_error_message(String::new().into());
    let clean_path = adult_hub_player::sanitize_media_url(&path);
    ui.set_status(format!("Loading: {clean_path}").into());
    ui.set_status_color(slint::Color::from_rgb_u8(154, 160, 180));
    match player.load_with_start(&path, headers, None) {
        Ok(()) => {
            // A file opened by hand was not handed out by the resolver, so no range of it is
            // booked under a session this client named: the name of the film that played
            // before it must not follow this one into a reopen or a quality report.
            super::descriptor::use_playback_session(None);
        }
        Err(error) => {
            // mpv never accepted the file: do not leave the UI claiming playback.
            ui.set_playing(false);
            ui.set_has_active_media(false);
            ui.set_player_state("failed".into());
            show_error(ui, error.to_string());
        }
    }
}

pub(super) fn reset_playback_speed(ui: &MainWindow, player: &Player) {
    if let Err(error) = player.set_speed(1.0) {
        crate::diagnostics::GLOBAL_LOG.w(
            "Player",
            &format!("could not reset playback speed: {error}"),
        );
    }
    ui.set_speed_label("1.0x".into());
}

pub fn stop_active_playback_for_navigation(
    ui: &MainWindow,
    player: Option<&Player>,
    reporter: &PlaybackReporter,
    session_ctrl: &PlaybackSessionController,
    current_item: &Arc<Mutex<Option<TvItem>>>,
    quality: Option<&crate::playback::PlaybackQualitySink>,
    seek: Option<&Arc<Mutex<SeekCoordinator>>>,
) {
    session_ctrl.next_request_id();
    let preview = seek.and_then(|state| {
        state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .preview_target()
    });
    let position = preview
        .or_else(|| player.and_then(Player::position))
        .unwrap_or_else(|| ui.get_position() as f64)
        .max(0.0);
    let duration = player
        .and_then(Player::duration)
        .unwrap_or_else(|| ui.get_duration() as f64)
        .max(0.0);
    let position_ms = (position * 1000.0) as u64;
    let duration_ms = (duration * 1000.0) as u64;

    if let Some(item) = current_item
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
    {
        let is_ended = ui.get_playback_ended_visible();
        let is_completed =
            PlaybackSessionController::is_playback_completed(position_ms, duration_ms, is_ended);
        session_ctrl.checkpoint_progress(&item, position_ms, duration_ms, is_completed);
        reporter.report_api_progress(&item.id, position_ms, duration_ms, is_completed);
        // The session is over: report what the player measured about it, once,
        // with the metrics version this server and this sample allow.
        if let (Some(sink), Some(player)) = (quality, player) {
            crate::playback::report_session_quality(reporter, &player.stats(), sink);
        }
    }
    session_ctrl.next_request_id();
    if let Some(state) = seek {
        state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .cancel_pending();
    }
    if let Some(player) = player {
        let _ = player.stop();
    }

    ui.set_has_active_media(false);
    ui.set_is_switching_movie(false);
    ui.set_player_subtitle("".into());
    ui.set_playing(false);
    ui.set_player_controls_visible(true);
    ui.set_player_more_controls_visible(false);
    ui.set_player_volume_flyout_open(false);
    ui.set_download_panel_open(false);
    ui.set_player_has_quality_alternatives(false);
    ui.set_player_quality_panel_open(false);
    ui.set_player_quality_subpage_open(false);
    ui.set_player_selected_quality_id("original".into());
    ui.set_player_selected_quality_label("Original".into());
    ui.set_player_quality_options(slint::ModelRc::default());
    ui.set_player_media_loaded(false);
    ui.set_player_title("".into());
    ui.set_position(0.0);
    ui.set_duration(0.0);
    ui.set_position_text("0:00".into());
    ui.set_duration_text("0:00".into());
    ui.set_playback_ended_visible(false);
    ui.set_autoplay_countdown_sec(0);
    ui.set_player_state("idle".into());
    ui.set_player_loading_message("".into());
    ui.set_player_error_message("".into());
    ui.set_hud_visible(false);
    ui.set_hud_text("".into());
    ui.set_status("Ready".into());
    ui.set_status_color(slint::Color::from_rgb_u8(158, 158, 158));
}
