//! Autoplay: picking the next item and switching to it.

use crate::MainWindow;
use crate::catalog::filter_catalog_items;
use crate::context::AppContext;
use adult_hub_client::TvItem;
use slint::ComponentHandle;

pub fn select_random_candidate(ctx: &AppContext, current_id: Option<&str>) -> Option<TvItem> {
    let session = ctx.credential_store.get().ok().flatten();
    let chosen_item: Option<TvItem> = if let Some(session) = &session {
        match adult_hub_client::AdultHubClient::new(&session.server_url) {
            Ok(client) => {
                let client = client.with_token(&session.access_token);
                let page_res = client.get_videos(&adult_hub_client::CatalogVideosQuery {
                    offset: Some(0),
                    limit: Some(50),
                    ..Default::default()
                });
                match page_res {
                    Ok(page) => {
                        let total = page.total_count;
                        let items = if total > 50 && fastrand::bool() {
                            let random_offset = fastrand::u64(0..total.saturating_sub(49));
                            client
                                .get_videos(&adult_hub_client::CatalogVideosQuery {
                                    offset: Some(random_offset),
                                    limit: Some(50),
                                    ..Default::default()
                                })
                                .map(|p| p.items)
                                .unwrap_or(page.items)
                        } else {
                            page.items
                        };
                        let items = items.into_iter().map(TvItem::from).collect::<Vec<_>>();
                        let filtered = filter_catalog_items(items, &ctx.local_store);
                        ctx.shuffle_engine.select_candidate(&filtered, current_id)
                    }
                    Err(err) => {
                        crate::diagnostics::GLOBAL_LOG
                            .w("Shuffle", &format!("Adult Hub random query failed: {err}"));
                        None
                    }
                }
            }
            Err(err) => {
                crate::diagnostics::GLOBAL_LOG
                    .w("Shuffle", &format!("Adult Hub client error: {err}"));
                None
            }
        }
    } else {
        None
    };

    chosen_item.or_else(|| {
        let catalog = ctx
            .catalog
            .cached_catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let filtered = filter_catalog_items(catalog, &ctx.local_store);
        ctx.shuffle_engine.select_candidate(&filtered, current_id)
    })
}

pub fn trigger_movie_switch(ui: &MainWindow, ctx: &AppContext, is_random: bool) {
    if ui.get_is_switching_movie() {
        crate::log_debug("movie_switch: ignoring duplicate switch request while in progress");
        return;
    }

    // 1. Invalidate previous in-flight requests immediately
    let request_id = ctx.session_ctrl.next_request_id();

    // 2. Checkpoint outgoing item's progress BEFORE touching playback state.
    //    A seek the viewer has not finished landing has no `time-pos` for its
    //    target yet, so the requested target is where they got to; without one,
    //    mpv's reading answers for the film on screen only while a file is loaded.
    let preview = ctx
        .playback
        .seek
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .preview_target();
    let pos = crate::playback::creditable_position(
        ui.get_player_media_loaded(),
        preview,
        ctx.player.as_ref().and_then(|p| p.position()),
    )
    .unwrap_or(0.0)
    .max(0.0);
    let dur = ctx
        .player
        .as_ref()
        .and_then(|p| p.duration())
        .unwrap_or(0.0)
        .max(0.0);
    let pos_ms = (pos * 1000.0) as u64;
    let dur_ms = (dur * 1000.0) as u64;

    let outgoing = ctx
        .playback
        .current_playing_item
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let Some(prev) = outgoing.as_ref() {
        if pos_ms >= 5000 {
            ctx.session_ctrl
                .checkpoint_progress(prev, pos_ms, dur_ms, false);
        }
    }

    // The outgoing film's seek target must not outlive it: it would otherwise be
    // read back as the incoming item's position by the next checkpoint.
    ctx.playback
        .seek
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .cancel_pending();

    // 3. Pause active audio/video without stopping mpv pipeline or discarding buffer in background
    if let Some(player) = &ctx.player {
        let _ = player.set_pause(true);
    }

    // 3. Immediately transition UI into resolving/loading state on the player screen
    ui.set_is_switching_movie(true);
    ui.set_movie_switch_message("Loading next movie…".into());
    ui.set_has_active_media(true);
    ui.set_playing(true);
    ui.set_player_media_loaded(false);
    ui.set_player_state("resolving".into());
    ui.set_player_loading_message("Selecting next video…".into());
    ui.set_player_title("".into());
    ui.set_player_subtitle("".into());
    ui.set_player_error_message(String::new().into());
    ui.set_toast_visible(false);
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
    *ctx.playback
        .active_quality_id
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = "original".to_string();
    *ctx.playback
        .current_video_variants
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Vec::new();
    if let Some(player) = &ctx.player {
        player.set_quality_variant(None);
    }
    ui.set_playback_ended_visible(false);
    ui.set_autoplay_countdown_sec(0);
    if ui.get_active_screen() != "player" {
        ctx.push_nav_destination(crate::handlers::browsing::current_nav_destination(ui, ctx));
    }
    ui.set_active_screen("player".into());
    ui.set_status(if is_random {
        "Selecting a random title…".into()
    } else {
        "Loading next movie…".into()
    });
    ui.set_status_color(slint::Color::from_rgb_u8(154, 160, 180));

    let weak = ui.as_weak();
    let ctx_worker = ctx.clone();
    let current_id = outgoing.as_ref().map(|item| item.id.clone());

    std::thread::spawn(move || {
        let final_item = if is_random {
            select_random_candidate(&ctx_worker, current_id.as_deref())
        } else {
            let next_opt = ctx_worker.get_next_contextual_item(current_id.as_deref());
            if next_opt.is_some() {
                next_opt
            } else {
                select_random_candidate(&ctx_worker, current_id.as_deref())
            }
        };

        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            // If request_id is stale (e.g. user navigated back or initiated another switch), drop it
            if !ctx_worker.session_ctrl.is_request_current(request_id) {
                return;
            }

            match final_item {
                Some(target) => {
                    if ctx_worker
                        .playback
                        .active_playback_context
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .is_empty()
                    {
                        ctx_worker.set_playback_context(
                            ctx_worker
                                .catalog
                                .cached_catalog
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .clone(),
                        );
                    }
                    ui.set_status(format!("Playing {}", target.title).into());
                    crate::playback::start_item_playback_with_resume_ctx(
                        &ui,
                        &ctx_worker,
                        target,
                        Some(false),
                    );
                }
                None => {
                    ui.set_is_switching_movie(false);
                    ui.set_player_state("failed".into());
                    let msg = if is_random {
                        "No random titles are available in this library"
                    } else {
                        "No next titles are available"
                    };
                    ui.set_player_error_message(msg.into());
                    ui.set_status(msg.into());
                    ui.set_status_color(slint::Color::from_rgb_u8(244, 177, 66));
                }
            }
        });
    });
}
