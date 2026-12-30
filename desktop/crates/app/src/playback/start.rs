//! Entry points that start playback for a catalogue row.

use crate::MainWindow;
use crate::context::AppContext;
use crate::phash::PhashCoordinator;
use crate::reporter::PlaybackReporter;
use crate::session::PlaybackSessionController;
use adult_hub_client::TvItem;
use adult_hub_player::Player;
use adult_hub_storage::CredentialStore;
use adult_hub_storage::LocalStore;
use std::sync::Arc;
use std::sync::Mutex;

use super::buffer_ceiling::apply_adaptive_buffer_ceiling;
use super::descriptor::{
    new_playback_session, resolve_adult_hub_stream_target, resolve_playback_descriptor,
    stream_headers_for_opening, use_playback_session,
};
use super::errors::{format_safe_adult_hub_error, show_error, show_playback_error};
use super::load::reset_playback_speed;
use super::start_resume::start_item_playback_with_resume_ctx;
use super::state::resolve_playback_resume_ms;
use super::text::{format_player_subtitle, resolve_media_input};

pub fn start_item_playback(
    ui: &MainWindow,
    player: &Player,
    item: TvItem,
    headers: &[String],
    credential_store: &Arc<CredentialStore>,
    local_store: &Arc<LocalStore>,
    reporter: &Arc<PlaybackReporter>,
    session_ctrl: &Arc<PlaybackSessionController>,
    current_item: &Arc<Mutex<Option<TvItem>>>,
    phash_coord: &Arc<PhashCoordinator>,
) {
    start_item_playback_with_resume(
        ui,
        player,
        item,
        headers,
        credential_store,
        local_store,
        reporter,
        session_ctrl,
        current_item,
        phash_coord,
        None,
    );
}

pub fn start_item_playback_with_resume(
    ui: &MainWindow,
    player: &Player,
    mut item: TvItem,
    headers: &[String],
    credential_store: &Arc<CredentialStore>,
    local_store: &Arc<LocalStore>,
    reporter: &Arc<PlaybackReporter>,
    session_ctrl: &Arc<PlaybackSessionController>,
    current_item: &Arc<Mutex<Option<TvItem>>>,
    phash_coord: &Arc<PhashCoordinator>,
    resume_choice: Option<bool>,
) {
    session_ctrl.next_request_id();

    // 1. Persist outgoing video's progress and stop session
    let prev = current_item
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let Some(prev) = prev {
        let pos = (player.position().unwrap_or(0.0) * 1000.0).max(0.0) as u64;
        let dur = (player.duration().unwrap_or(0.0) * 1000.0).max(0.0) as u64;
        let is_completed = PlaybackSessionController::is_playback_completed(pos, dur, false);
        session_ctrl.checkpoint_progress(&prev, pos, dur, is_completed);
        reporter.report_api_progress(&prev.id, pos, dur, is_completed);
    }

    // 2. Resolve stream URL
    let session = credential_store.get().ok().flatten();
    let resolver_url =
        crate::context::AppContext::resolve_effective_resolver_url(local_store, credential_store);

    let is_direct_media = item.is_direct_media() || item.id == "sample" || item.id == "sample2";
    let (stream_url, _play_method, required_headers) = if is_direct_media {
        match PlaybackSessionController::resolve_stream_url(
            &item,
            session.as_ref().map(|s| s.server_url.as_str()),
            resolver_url.as_deref(),
            session.as_ref().map(|s| s.access_token.as_str()),
        ) {
            Ok((url, method)) => (url, method, Vec::new()),
            Err(err) => {
                *current_item
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(item.clone());
                ui.set_has_active_media(true);
                ui.set_player_title(crate::catalog::display_title(&item).into());
                ui.set_player_subtitle(format_player_subtitle(&item).into());
                ui.set_active_screen("player".into());
                ui.invoke_focus_keys();
                show_error(ui, err.clone());
                ui.set_toast_message(err.into());
                ui.set_toast_type("error".into());
                ui.set_toast_action_text("".into());
                ui.set_toast_visible(true);
                return;
            }
        }
    } else {
        let Some(session) = session.as_ref() else {
            ui.set_player_state("failed".into());
            show_error(ui, "Sign in to Adult Hub before playing this item.");
            return;
        };
        let client = match adult_hub_client::AdultHubClient::new(&session.server_url) {
            Ok(c) => c.with_token(&session.access_token),
            Err(err) => {
                ui.set_player_state("failed".into());
                show_error(ui, format!("Failed to initialize Adult Hub client: {err}"));
                return;
            }
        };
        let descriptor = match resolve_playback_descriptor(&client, &mut item, local_store, true) {
            Ok(d) => d,
            Err(err) => {
                let not_found = matches!(&err, adult_hub_client::AdultHubError::NotFound(_));
                let safe_msg = if not_found {
                    "This item is no longer in the Adult Hub catalog. Remove it from history?"
                        .to_string()
                } else {
                    format!(
                        "Could not resolve Adult Hub playback: {}",
                        format_safe_adult_hub_error(&err)
                    )
                };
                ui.set_player_state("failed".into());
                show_error(ui, safe_msg.clone());
                if not_found {
                    ui.set_toast_remove_item_id(item.id.clone().into());
                    ui.set_toast_message(safe_msg.into());
                    ui.set_toast_type("warning".into());
                    ui.set_toast_action_text("Remove".into());
                    ui.set_toast_visible(true);
                }
                return;
            }
        };
        // Server buffer advice is applied from the cache; a stale cache only
        // schedules a background refresh, so the start path never waits on it. The
        // cached ceiling is bound to the film it was received for, so a new film never
        // inherits another film's numbers.
        let average_bitrate_bps = descriptor
            .file_size_bytes
            .zip(descriptor.duration_seconds)
            .filter(|(_, seconds)| *seconds > 0.0)
            .map(|(bytes, seconds)| bytes as f64 * 8.0 / seconds);
        apply_adaptive_buffer_ceiling(player, &client, average_bitrate_bps, &item.id);

        match resolve_adult_hub_stream_target(&client, &descriptor, None) {
            Ok(res) => res,
            Err(err) => {
                ui.set_player_state("failed".into());
                show_error(ui, format!("Could not resolve Adult Hub playback: {err}"));
                return;
            }
        }
    };

    // A stream the resolver handed out gets a session of its own; a file played directly was
    // never handed out, so its opening names none and must not inherit the session of the film
    // that played before it.
    let stream_session = (!is_direct_media).then(new_playback_session);
    let stream_headers =
        stream_headers_for_opening(headers, &required_headers, stream_session.as_deref());

    // 3. Determine resume position
    let duration_ms = item.runtime_ticks.map(|t| (t / 10_000) as u64).unwrap_or(0);
    let mut start_pos_secs = 0.0;

    let mut server_progress = None;
    if let Some(session) = session.as_ref() {
        if let Ok(client) = adult_hub_client::AdultHubClient::new(&session.server_url) {
            let authed_client = client.with_token(&session.access_token);
            if let Ok(progress) = authed_client.get_watch_progress(&item.id) {
                server_progress = progress;
            }
        }
    }

    let calculated_resume_ms =
        resolve_playback_resume_ms(server_progress.as_ref(), local_store, session_ctrl, &item);

    match resume_choice {
        Some(true) => {
            if let Some(resume_ms) = calculated_resume_ms {
                start_pos_secs = resume_ms as f64 / 1000.0;
            }
        }
        Some(false) => {
            start_pos_secs = 0.0;
        }
        None => {
            if let Some(resume_ms) = calculated_resume_ms {
                if PlaybackSessionController::should_prompt_resume(resume_ms, duration_ms) {
                    start_pos_secs = resume_ms as f64 / 1000.0;
                }
            }
        }
    }

    // 4. Update UI & current item
    *current_item
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(item.clone());
    ui.set_has_active_media(true);
    ui.set_playing(true);
    ui.set_player_state("loading".into());
    ui.set_player_is_favorite(item.is_favorite);
    ui.set_player_favorite_enabled(!item.is_telegram() && uuid::Uuid::parse_str(&item.id).is_ok());
    ui.set_player_error_message(String::new().into());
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
    ui.set_player_title(crate::catalog::display_title(&item).into());
    ui.set_player_subtitle(format_player_subtitle(&item).into());
    ui.set_player_is_telegram_stream(item.is_telegram());
    ui.set_player_has_quality_alternatives(false);
    ui.set_player_quality_subpage_open(false);
    ui.set_player_selected_quality_id("original".into());
    ui.set_player_selected_quality_label("Original".into());
    ui.set_player_quality_options(slint::ModelRc::default());
    player.set_quality_variant(None);
    ui.set_url_text(stream_url.clone().into());
    ui.set_status(format!("Loading: {}", item.title).into());
    ui.set_status_color(slint::Color::from_rgb_u8(154, 160, 180));
    ui.set_active_screen("player".into());
    ui.invoke_focus_keys();

    // 5. Start player & session reporting
    let start_pos_opt = if start_pos_secs > 0.0 {
        Some(start_pos_secs)
    } else {
        None
    };
    let path = resolve_media_input(&stream_url);
    reset_playback_speed(ui, player);
    if let Err(e) = player.load_with_start(&path, &stream_headers, start_pos_opt) {
        // mpv never accepted the file: drop the optimistic playback flags but
        // keep the item so the error screen's retry can start it again.
        ui.set_playing(false);
        ui.set_has_active_media(false);
        ui.set_player_state("failed".into());
        show_playback_error(
            ui,
            if start_pos_secs > 0.0 {
                "Could not resume video from saved position"
            } else {
                "Could not load video stream"
            },
            e.to_string(),
        );
        return;
    }
    // Named only once mpv holds the file, so a rejected load leaves the session of the
    // opening still on screen untouched and a quality switch reopens under the right name.
    use_playback_session(stream_session.as_deref());

    if !item.is_direct_media() {
        match serde_json::to_string(&item) {
            Ok(item_json) => {
                if let Err(error) = local_store.record_watch_history(&item.id, &item_json) {
                    crate::diagnostics::GLOBAL_LOG.w(
                        "WatchHistory",
                        &format!("Could not save watch history: {error}"),
                    );
                }
            }
            Err(error) => crate::diagnostics::GLOBAL_LOG.w(
                "WatchHistory",
                &format!("Could not serialize watch history item: {error}"),
            ),
        }
    }

    // 6. Enqueue pHash video matching if enabled
    let phash_enabled = local_store
        .get_setting("phash_on_playback")
        .ok()
        .flatten()
        .map(|v| v == "true" || v == "1")
        .unwrap_or(false);
    if phash_enabled && (item.source_provider.is_some() || item.is_telegram()) {
        phash_coord.enqueue_generation(&item, None);
    }
}

pub fn start_item_playback_ctx(ui: &MainWindow, ctx: &AppContext, item: TvItem) {
    start_item_playback_with_resume_ctx(ui, ctx, item, None);
}

/// Puts the player screen into its resolving state. Every field is reset so
/// nothing from the previous item (title, quality, errors) leaks through.
pub(super) fn show_player_resolving(ui: &MainWindow, item: &TvItem, selected_quality: &str) {
    ui.set_has_active_media(true);
    ui.set_playing(true);
    ui.set_player_is_favorite(item.is_favorite);
    ui.set_player_favorite_enabled(!item.is_telegram() && item.source_provider.is_some());
    ui.set_player_error_message(String::new().into());
    ui.set_toast_visible(false); // Clear any stale error toast
    ui.set_player_controls_visible(true);
    ui.set_player_more_controls_visible(false);
    ui.set_player_volume_flyout_open(false);
    ui.set_download_panel_open(false);
    ui.set_player_has_quality_alternatives(false);
    ui.set_player_quality_panel_open(false);
    ui.set_player_quality_subpage_open(false);
    ui.set_player_selected_quality_id(selected_quality.into());
    ui.set_player_selected_quality_label(if selected_quality == "original" {
        "Original".into()
    } else {
        selected_quality.into()
    });
    ui.set_player_quality_options(slint::ModelRc::default());
    ui.set_player_media_loaded(false);
    ui.set_player_state("resolving".into());
    ui.set_player_loading_message("Resolving stream address…".into());
    ui.set_player_title(crate::catalog::display_title(item).into());
    ui.set_player_subtitle(format_player_subtitle(item).into());
    ui.set_status(format!("Preparing: {}", item.title).into());
    ui.set_status_color(slint::Color::from_rgb_u8(154, 160, 180));
    ui.set_player_is_telegram_stream(item.is_telegram());
    ui.set_player_has_quality_alternatives(false);
    ui.set_player_quality_subpage_open(false);
}

#[allow(dead_code)]
pub fn play_random_catalog_item(
    ui: &MainWindow,
    _player: &Player,
    _headers: &[String],
    _credential_store: &Arc<CredentialStore>,
    _local_store: &Arc<LocalStore>,
    _reporter: &Arc<PlaybackReporter>,
    _session_ctrl: &Arc<PlaybackSessionController>,
    _current_item: &Arc<Mutex<Option<TvItem>>>,
    _cached_catalog: &Arc<Mutex<Vec<TvItem>>>,
    _phash_coord: &Arc<PhashCoordinator>,
) {
    ui.invoke_play_random();
}

#[allow(dead_code)]
pub fn play_random_catalog_item_ctx(ui: &MainWindow, _ctx: &AppContext) {
    ui.invoke_play_random();
}
