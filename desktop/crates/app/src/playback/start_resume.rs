//! The resume-aware start path shared by the detail screen and autoplay.

use crate::MainWindow;
use crate::context::AppContext;
use crate::session::PlaybackSessionController;
use adult_hub_client::TvItem;
use slint::ComponentHandle;

use super::buffer_ceiling::apply_adaptive_buffer_ceiling;
use super::descriptor::{
    new_playback_session, resolve_adult_hub_stream_target, resolve_playback_descriptor,
    stream_headers_for_opening, use_playback_session,
};
use super::errors::{
    format_safe_adult_hub_error, show_error, show_playback_error, show_session_expired_prompt,
};
use super::load::reset_playback_speed;
use super::quality::{format_variant_options, update_slint_quality_options};
use super::start::show_player_resolving;
use super::state::resolve_playback_resume_ms;
use super::text::resolve_media_input;

pub fn start_item_playback_with_resume_ctx(
    ui: &MainWindow,
    ctx: &AppContext,
    item: TvItem,
    resume_choice: Option<bool>,
) {
    start(ui, ctx, item, resume_choice, None);
}

pub(crate) fn start_handoff(ui: &MainWindow, ctx: &AppContext, item: TvItem, seconds: u32) {
    start(ui, ctx, item, Some(false), Some(seconds));
}

fn start(
    ui: &MainWindow,
    ctx: &AppContext,
    mut item: TvItem,
    resume_choice: Option<bool>,
    handoff_seconds: Option<u32>,
) {
    let Some(player) = ctx.player.clone() else {
        show_error(ui, "libmpv is not available");
        return;
    };

    // Ignore duplicate dispatch if this exact item is already resolving or loading
    if (ui.get_player_state() == "resolving" || ui.get_player_state() == "loading")
        && ctx
            .playback
            .current_playing_item
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|cur| cur.id == item.id)
    {
        return;
    }

    let request_id = ctx.session_ctrl.next_request_id();
    crate::log_debug(&format!(
        "playback req={request_id}: dispatch direct={} telegram={}",
        item.is_direct_media(),
        item.is_telegram()
    ));

    // 1. Checkpoint outgoing video's progress BEFORE touching playback state
    let preview = ctx
        .playback
        .seek
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .preview_target();
    let pos =
        (preview.unwrap_or_else(|| player.position().unwrap_or(0.0)) * 1000.0).max(0.0) as u64;
    let dur = (player.duration().unwrap_or(0.0) * 1000.0).max(0.0) as u64;
    let is_same_item = ctx
        .playback
        .current_playing_item
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .is_some_and(|cur| cur.id == item.id);
    let preserve_quality = is_same_item;

    let prev_item = ctx
        .playback
        .current_playing_item
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();

    if let Some(prev) = prev_item {
        let is_completed = PlaybackSessionController::is_playback_completed(pos, dur, false);
        if prev.id != item.id {
            ctx.session_ctrl
                .checkpoint_progress(&prev, pos, dur, is_completed);
            ctx.reporter
                .report_api_progress(&prev.id, pos, dur, is_completed);
        }
    }

    ctx.playback
        .seek
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .cancel_pending();

    // Pause outgoing playback without stopping mpv pipeline or discarding buffer
    let _ = player.set_pause(true);

    let initial_quality_id = ctx
        .playback
        .active_quality_id
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let selected_quality = if preserve_quality && initial_quality_id != "original" {
        initial_quality_id
    } else {
        *ctx.playback
            .active_quality_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = "original".to_string();
        "original".to_string()
    };

    // 2. Immediately update UI to show player screen and loading/resolving overlay
    *ctx.playback
        .current_playing_item
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(item.clone());
    show_player_resolving(ui, &item, &selected_quality);
    *ctx.playback
        .current_video_variants
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Vec::new();
    player.set_quality_variant(None);

    if ui.get_active_screen() != "player" {
        if ui.get_active_screen() == "browse" {
            ui.invoke_cache_catalog_view();
            if ui.get_active_category() == "Random" {
                ui.set_last_content_screen("browse".into());
            }
        }
        ctx.push_nav_destination(crate::handlers::browsing::current_nav_destination(ui, ctx));
    }
    ui.set_active_screen("player".into());
    ui.invoke_focus_keys();

    // 3. Resolve stream URL in background thread
    let weak_ui = ui.as_weak();
    let ctx_clone = ctx.clone();
    let headers = ctx.headers.clone();

    std::thread::spawn(move || {
        let resolve_started = std::time::Instant::now();
        let session = ctx_clone.credential_store.get().ok().flatten();
        let resolver_url = ctx_clone.get_resolver_url();

        let mut server_progress = None;
        // What the buffer ceiling needs, decided where the descriptor is: the client,
        // the bitrate the byte budget is priced at and the film the advice belongs to.
        // Writing it into mpv waits for the load below, under the request guard.
        let advice_for: Option<(adult_hub_client::AdultHubClient, Option<f64>, String)>;
        let resolution_result = {
            let Some(session) = session.as_ref() else {
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak_ui.upgrade() {
                        if !ctx_clone.session_ctrl.is_request_current(request_id) {
                            return;
                        }
                        ui.set_player_state("failed".into());
                        ui.set_is_changing_quality(false);
                        ui.set_is_switching_movie(false);
                        show_error(&ui, "Sign in to Adult Hub before playing this item.");
                        ui.set_toast_message(
                            "Sign in to Adult Hub before playing this item.".into(),
                        );
                        ui.set_toast_type("error".into());
                        ui.set_toast_action_text("".into());
                        ui.set_toast_visible(true);
                    }
                });
                return;
            };

            let client = match adult_hub_client::AdultHubClient::new(&session.server_url) {
                Ok(c) => c.with_token(&session.access_token),
                Err(err) => {
                    let msg = format!("Failed to initialize Adult Hub client: {err}");
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak_ui.upgrade() {
                            if !ctx_clone.session_ctrl.is_request_current(request_id) {
                                return;
                            }
                            ui.set_player_state("failed".into());
                            ui.set_is_changing_quality(false);
                            ui.set_is_switching_movie(false);
                            show_error(&ui, msg.clone());
                            ui.set_toast_message(msg.into());
                            ui.set_toast_type("error".into());
                            ui.set_toast_action_text("".into());
                            ui.set_toast_visible(true);
                        }
                    });
                    return;
                }
            };

            if handoff_seconds.is_none()
                && let Ok(progress) = client.get_watch_progress(&item.id)
            {
                server_progress = progress;
            }

            let mut descriptor =
                resolve_playback_descriptor(&client, &mut item, &ctx_clone.local_store, true);
            let mut refresh_rejected = false;
            if descriptor
                .as_ref()
                .err()
                .is_some_and(|err| err.is_unauthorized())
            {
                match crate::download::refresh_adult_hub_session_if_current(&ctx_clone, session) {
                    Ok(updated) => {
                        client.set_token(Some(updated.access_token));
                        descriptor = resolve_playback_descriptor(
                            &client,
                            &mut item,
                            &ctx_clone.local_store,
                            true,
                        );
                    }
                    Err(error) => {
                        refresh_rejected = error.requires_sign_in()
                            && ctx_clone.credential_store.get().ok().flatten().is_some_and(
                                |current| current.access_token == session.access_token,
                            );
                    }
                }
            }

            let descriptor = match descriptor {
                Ok(d) => d,
                Err(err) => {
                    let not_found = matches!(&err, adult_hub_client::AdultHubError::NotFound(_));
                    let failed_item_id = item.id.clone();
                    let safe_err = format_safe_adult_hub_error(&err);
                    let msg = if not_found {
                        "This item is no longer in the Adult Hub catalog. Remove it from history?"
                            .to_string()
                    } else {
                        format!("Could not resolve Adult Hub playback: {safe_err}")
                    };
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak_ui.upgrade() {
                            if !ctx_clone.session_ctrl.is_request_current(request_id) {
                                return;
                            }
                            ui.set_player_state("failed".into());
                            ui.set_is_changing_quality(false);
                            ui.set_is_switching_movie(false);
                            show_error(&ui, msg.clone());
                            if refresh_rejected {
                                show_session_expired_prompt(&ui);
                            } else if not_found {
                                ui.set_toast_remove_item_id(failed_item_id.into());
                                ui.set_toast_message(msg.into());
                                ui.set_toast_type("warning".into());
                                ui.set_toast_action_text("Remove".into());
                                ui.set_toast_visible(true);
                            } else {
                                ui.set_toast_message(msg.into());
                                ui.set_toast_type("error".into());
                                ui.set_toast_action_text("".into());
                                ui.set_toast_visible(true);
                            }
                        }
                    });
                    return;
                }
            };

            let average_bitrate_bps = descriptor
                .file_size_bytes
                .zip(descriptor.duration_seconds)
                .filter(|(_, seconds)| *seconds > 0.0)
                .map(|(bytes, seconds)| bytes as f64 * 8.0 / seconds);
            advice_for = Some((client.clone(), average_bitrate_bps, item.id.clone()));

            let quality_fallback = selected_quality != "original"
                && descriptor.rendition_by_id(&selected_quality).is_none();
            let selected_quality = if quality_fallback {
                *ctx_clone
                    .playback
                    .active_quality_id
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = "original".to_string();
                "original".to_string()
            } else {
                selected_quality
            };
            let mut variants: Vec<adult_hub_client::VideoVariantDto> = descriptor
                .renditions
                .iter()
                .map(|r| adult_hub_client::VideoVariantDto {
                    id: r.id.clone(),
                    source_label: (!descriptor.sources.is_empty()).then(|| "Auto".to_string()),
                    is_original: r.is_default,
                    width: r.width,
                    height: r.height,
                    codec: None,
                    mime_type: r.mime_type.clone(),
                    file_size: r.file_size_bytes,
                    duration: descriptor.duration_seconds,
                    bitrate: None,
                    estimated_average_bitrate: None,
                })
                .collect();
            variants.extend(descriptor.sources.iter().flat_map(|source| {
                source
                    .renditions
                    .iter()
                    .map(|r| adult_hub_client::VideoVariantDto {
                        id: r.id.clone(),
                        source_label: Some(source.label.clone()),
                        is_original: r.is_default,
                        width: r.width,
                        height: r.height,
                        codec: None,
                        mime_type: r.mime_type.clone(),
                        file_size: r.file_size_bytes,
                        duration: descriptor.duration_seconds,
                        bitrate: None,
                        estimated_average_bitrate: None,
                    })
            }));

            let weak_ui_q = weak_ui.clone();
            let variants_q = variants.clone();
            let active_q = selected_quality.clone();
            let quality_fallback_q = quality_fallback;
            let player_q = ctx_clone.player.clone();
            let ctx_q = ctx_clone.clone();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak_ui_q.upgrade() else {
                    return;
                };
                if !ctx_q.session_ctrl.is_request_current(request_id) {
                    return;
                }

                *ctx_q
                    .playback
                    .current_video_variants
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = variants_q.clone();

                ui.set_player_selected_quality_id(active_q.clone().into());
                if quality_fallback_q {
                    ui.set_toast_message(
                        "The selected source or quality is unavailable. Using Auto.".into(),
                    );
                    ui.set_toast_type("warning".into());
                    ui.set_toast_action_text("".into());
                    ui.set_toast_visible(true);
                }
                if variants_q.len() > 1 {
                    let opts = format_variant_options(&variants_q, &active_q);
                    let active_label = opts
                        .iter()
                        .find(|o| o.id == active_q)
                        .map(|o| o.label.to_string())
                        .unwrap_or_else(|| "Original".to_string());
                    ui.set_player_has_quality_alternatives(true);
                    ui.set_player_selected_quality_label(active_label.clone().into());
                    if let Some(p) = player_q {
                        p.set_quality_variant(Some(active_label));
                    }
                    update_slint_quality_options(&ui, &opts);
                }
            });

            resolve_adult_hub_stream_target(&client, &descriptor, Some(&selected_quality))
        };

        let (stream_url, _play_method, required_headers) = match resolution_result {
            Ok(res) => {
                crate::log_debug(&format!(
                    "playback req={request_id}: resolved in {} ms, method={:?}, headers={}",
                    resolve_started.elapsed().as_millis(),
                    res.1,
                    res.2.len()
                ));
                res
            }
            Err(err) => {
                crate::log_debug(&format!(
                    "playback req={request_id}: resolve failed after {} ms: {err}",
                    resolve_started.elapsed().as_millis()
                ));
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak_ui.upgrade() {
                        if !ctx_clone.session_ctrl.is_request_current(request_id) {
                            return;
                        }
                        if item.is_telegram()
                            && (resolver_url.is_none()
                                || resolver_url.as_deref().unwrap_or("").trim().is_empty())
                        {
                            ui.set_player_state("failed".into());
                            // The switch is over: the resolver prompt takes over,
                            // but the shuffle button must not stay blocked until
                            // the viewer leaves the screen.
                            ui.set_is_switching_movie(false);
                            ui.set_resolver_prompt_dialog_visible(true);
                            ui.set_toast_message(
                                "Resolver URL required to stream Telegram videos. Click here to configure.".into(),
                            );
                            ui.set_toast_type("warning".into());
                            ui.set_toast_action_text("Configure".into());
                            ui.set_toast_visible(true);
                        } else {
                            ui.set_player_state("failed".into());
                            show_error(&ui, err.clone());
                            ui.set_toast_message(err.into());
                            ui.set_toast_type("error".into());
                            ui.set_toast_action_text("".into());
                            ui.set_toast_visible(true);
                        }
                    }
                });
                return;
            }
        };

        // One session per opening, named before the first range of this film is asked for and
        // carried by every later reopen of the same file: a seek is a new connection to the
        // stream route, and only a request that names the session it is superseding lets the
        // resolver retire the window the viewer just left behind.
        let stream_session = new_playback_session();
        let stream_headers =
            stream_headers_for_opening(&headers, &required_headers, Some(stream_session.as_str()));

        // Determine resume position
        let duration_ms = item.runtime_ticks.map(|t| (t / 10_000) as u64).unwrap_or(0);
        let mut start_pos_secs = 0.0;

        let calculated_resume_ms = resolve_playback_resume_ms(
            server_progress.as_ref(),
            &ctx_clone.local_store,
            &ctx_clone.session_ctrl,
            &item,
        );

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

        if let Some(seconds) = handoff_seconds {
            start_pos_secs = f64::from(seconds);
            if duration_ms > 0 {
                start_pos_secs =
                    start_pos_secs.min(duration_ms.saturating_sub(1000) as f64 / 1000.0);
            }
        }

        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak_ui.upgrade() {
                if !ctx_clone.session_ctrl.is_request_current(request_id) {
                    return;
                }
                ui.set_player_state("loading".into());
                ui.set_player_loading_message("Opening media stream…".into());
                ui.set_url_text(stream_url.clone().into());
                ui.set_status(format!("Loading: {}", item.title).into());

                let start_pos_opt = if start_pos_secs > 0.0 {
                    Some(start_pos_secs)
                } else {
                    None
                };
                *ctx_clone
                    .playback
                    .pending_resume_position
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = start_pos_opt;

                let path = resolve_media_input(&stream_url);
                reset_playback_speed(&ui, &player);
                // The one start path the player screen uses is also the one that has to
                // hand the ceiling over: an advice bound to the outgoing film is retired
                // here, a fresh one for this film is applied, and neither is applied from
                // a request the viewer has already left behind.
                if let Some((client, bitrate, advice_item)) = advice_for.as_ref() {
                    apply_adaptive_buffer_ceiling(&player, client, *bitrate, advice_item);
                }
                crate::log_debug(&format!(
                    "playback req={request_id}: handing file to mpv, resume_pos={start_pos_secs:.1}s"
                ));
                let mut stream_headers = stream_headers;
                if let Some(session) = session.as_ref() {
                    super::descriptor::use_current_stream_bearer(
                        &ctx_clone,
                        session,
                        &stream_url,
                        &mut stream_headers,
                    );
                }
                // A different film is a different session: the watch clock starts
                // empty so no seconds and no start latency of the outgoing movie
                // are attributed to this one. A quality switch of the same film
                // reloads without coming here, and keeps its measurement.
                ctx_clone
                    .playback
                    .watch
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .begin_session(std::time::Instant::now());
                if let Err(e) = player.load_with_start(&path, &stream_headers, start_pos_opt) {
                    // mpv never accepted the file: drop the optimistic
                    // playback flags but keep the item so the error screen's
                    // retry can start it again.
                    crate::log_debug(&format!(
                        "playback req={request_id}: mpv rejected load: {e}"
                    ));
                    ui.set_playing(false);
                    ui.set_has_active_media(false);
                    ui.set_player_state("failed".into());
                    show_playback_error(
                        &ui,
                        if start_pos_secs > 0.0 {
                            "Could not resume video from saved position"
                        } else {
                            "Could not load video stream"
                        },
                        e.to_string(),
                    );
                    return;
                }
                // The file is mpv's now, so this opening owns the session its ranges are
                // booked under. A request the viewer already left behind returned above
                // without reaching this line, and a rejected load never publishes a name no
                // range was ever opened under.
                use_playback_session(Some(&stream_session));
                let _ = player.set_pause(false);
                ui.set_playing(true);
                crate::log_debug(&format!("playback req={request_id}: mpv accepted load"));

                if !item.is_direct_media() {
                    if let Ok(item_json) = serde_json::to_string(&item) {
                        let _ = ctx_clone
                            .local_store
                            .record_watch_history(&item.id, &item_json);
                    }
                }

                // A new playback session starts with no quality report sent.
                ctx_clone
                    .playback
                    .quality_reported
                    .store(false, std::sync::atomic::Ordering::SeqCst);
                let phash_enabled = ctx_clone
                    .local_store
                    .get_setting("phash_on_playback")
                    .ok()
                    .flatten()
                    .map(|v| v == "true" || v == "1")
                    .unwrap_or(false);
                if phash_enabled && (item.source_provider.is_some() || item.is_telegram()) {
                    ctx_clone.phash_coord.enqueue_generation(&item, None);
                }
            }
        });
    });
}
