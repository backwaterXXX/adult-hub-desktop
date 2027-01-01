//! Play buttons of the detail screen.

use crate::MainWindow;
use crate::catalog::sample_catalog_tv_items;
use crate::context::AppContext;
use crate::playback::show_error;
use adult_hub_client::TvItem;
use slint::ComponentHandle;

/// Play/resume from the Details screen and the random-contextual start.
pub(super) fn install_detail_playback_handlers(ui: &MainWindow, ctx: &AppContext) {
    let cached_catalog = ctx.catalog.cached_catalog.clone();

    {
        let weak = ui.as_weak();
        let ctx_play = ctx.clone();
        let player = ctx.player.clone();
        let cached_catalog = cached_catalog.clone();
        ui.on_play_detail_item(move |id, resume| {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_detail_visible(false);
            let id = id.to_string();

            if ui.get_active_screen() == "player" {
                let current_id = ctx_play
                    .playback
                    .current_playing_item
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .as_ref()
                    .map(|i| i.id.clone());
                if current_id.as_deref() == Some(&id) {
                    ctx_play
                        .playback
                        .player_paused_for_details
                        .store(false, std::sync::atomic::Ordering::SeqCst);
                    if resume {
                        // Keep current media and position without re-resolving or resetting player
                        if let Some(player) = &player {
                            let _ = player.set_pause(false);
                        }
                        ui.set_playing(true);
                        return;
                    } else {
                        // Play from start: seek to 0 without re-resolving
                        if let Some(player) = &player {
                            let _ = player.seek_absolute(0.0);
                            let _ = player.set_pause(false);
                        }
                        ui.set_playing(true);
                        return;
                    }
                }
            }

            let target_item = ctx_play
                .find_catalog_item(&id)
                .or_else(|| {
                    ctx_play
                        .playback
                        .detail_active_item
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone()
                })
                .or_else(|| {
                    if id == "sample" {
                        Some(sample_catalog_tv_items()[0].clone())
                    } else {
                        None
                    }
                });
            let target_item = match target_item {
                Some(item) => item,
                None => {
                    show_error(
                        &ui,
                        "This item is no longer in the current catalog. Refresh and try again.",
                    );
                    return;
                }
            };

            ctx_play.set_playback_context(
                cached_catalog
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone(),
            );
            crate::playback::start_item_playback_with_resume_ctx(
                &ui,
                &ctx_play,
                target_item,
                Some(resume),
            );
        });
    }

    {
        let weak = ui.as_weak();
        let cached_catalog = cached_catalog.clone();
        let ctx_random = ctx.clone();
        ui.on_play_random_contextual(move |mode| {
            let Some(ui) = weak.upgrade() else { return };
            let catalog = cached_catalog
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let current_id = ui.get_detail_id().to_string();
            let Some(current) = catalog.iter().find(|item| item.id == current_id) else {
                show_error(
                    &ui,
                    "Open a video detail page before using contextual shuffle.",
                );
                return;
            };

            let is_video_item = |item: &&TvItem| {
                item.genres
                    .iter()
                    .all(|tag| !tag.starts_with("__adult_hub_"))
                    && item.id != "sample"
            };
            let mut candidates = catalog
                .iter()
                .filter(is_video_item)
                .filter(|item| item.id != current_id)
                .filter(|item| match mode.as_str() {
                    "unwatched" => !item.is_played,
                    "performer" => current.people.iter().any(|person| {
                        person
                            .person_type
                            .as_deref()
                            .is_none_or(|kind| kind.eq_ignore_ascii_case("actor"))
                            && item
                                .people
                                .iter()
                                .any(|candidate| candidate.name.eq_ignore_ascii_case(&person.name))
                    }),
                    "genre" => current
                        .genres
                        .iter()
                        .filter(|genre| !genre.starts_with("__adult_hub_"))
                        .any(|genre| {
                            item.genres
                                .iter()
                                .any(|candidate| candidate.eq_ignore_ascii_case(genre))
                        }),
                    _ => true,
                })
                .cloned()
                .collect::<Vec<_>>();

            if candidates.is_empty() && mode != "default" {
                candidates = catalog
                    .iter()
                    .filter(is_video_item)
                    .filter(|item| item.id != current_id)
                    .cloned()
                    .collect();
            }
            if candidates.is_empty() {
                show_error(&ui, "No other catalog videos are available for shuffle.");
                return;
            }
            // Every title in the queue the detail screen is standing in has the
            // same chance. A wall-clock nanosecond is not uniform modulo a list
            // length, and two presses in the same tick used to repeat.
            let index = fastrand::usize(0..candidates.len());
            let target = candidates.swap_remove(index);
            ui.set_detail_visible(false);
            ctx_random.set_playback_context(catalog.clone());
            crate::playback::start_item_playback_ctx(&ui, &ctx_random, target);
        });
    }
}
