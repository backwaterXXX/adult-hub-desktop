//! Screen switching, back navigation and the destination snapshot it replays.
use super::*;

pub fn current_nav_destination(
    ui: &MainWindow,
    ctx: &crate::context::AppContext,
) -> crate::context::NavDestination {
    use crate::context::NavDestination;
    let active = ui.get_active_screen();
    match active.as_str() {
        "home" => NavDestination::Home,
        "browse" => {
            let is_search = ui.get_is_catalog_search_results();
            NavDestination::Browse {
                category: ui.get_active_category().to_string(),
                is_search,
                search_query: if is_search {
                    ui.get_search_query().to_string()
                } else if ui.get_active_category() == "Performers" {
                    String::new()
                } else {
                    ui.get_search_applied_query().to_string()
                },
                search_results_filter: ui.get_search_results_filter().to_string(),
                genre_query: ui.get_catalog_genre_query().to_string(),
                studio_query: ui.get_catalog_studio_query().to_string(),
                performer_query: ui.get_catalog_performer_query().to_string(),
                performer_search_query: ui.get_performer_search_query().to_string(),
                performer_letter: ui.get_performer_letter().to_string(),
                performers_photo_only: ui.get_performers_photo_only(),
                drilldown: ui.get_catalog_category_drilldown(),
            }
        }
        "channels" => NavDestination::Channels,
        "settings" => NavDestination::Settings,
        "video-details" => NavDestination::VideoDetails {
            id: ui.get_detail_id().to_string(),
        },
        "performer-details" => {
            let pid = ui.get_performer_id().to_string();
            let key = if !pid.is_empty() {
                pid
            } else {
                let name = ui.get_performer_name().to_string();
                if name.starts_with("name:") {
                    name
                } else if !name.is_empty() {
                    format!("name:{name}")
                } else {
                    String::new()
                }
            };
            NavDestination::PerformerDetails { name: key }
        }
        "studio-details" => NavDestination::StudioDetails {
            name: ui.get_studio_name().to_string(),
        },
        "player" => NavDestination::Player {
            // The player's own item, not the details screen's id: playback can
            // be started from a card without ever populating `detail_id`, and
            // a stale id here sent Back to Home instead of the real screen.
            id: ctx
                .playback
                .current_playing_item
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .map(|item| item.id.clone())
                .unwrap_or_else(|| ui.get_detail_id().to_string()),
        },
        _ => NavDestination::Home,
    }
}

pub fn restore_nav_destination(
    ui: &MainWindow,
    ctx: &AppContext,
    dest: crate::context::NavDestination,
) {
    use crate::context::NavDestination;
    ctx.nav.is_navigating_back.store(true, Ordering::SeqCst);
    match dest {
        NavDestination::Home => {
            ui.invoke_switch_screen("home".into());
        }
        NavDestination::Browse {
            category,
            is_search,
            search_query,
            search_results_filter,
            genre_query,
            studio_query,
            performer_query,
            performer_search_query,
            performer_letter,
            performers_photo_only,
            drilldown,
        } => {
            ui.set_active_screen("browse".into());
            // The active-category change clears applied query in Slint, so
            // restore this category before restoring its saved query below.
            ui.set_active_category(category.clone().into());
            ui.set_search_query(search_query.clone().into());
            ui.set_search_applied_query(search_query.clone().into());
            ui.set_search_results_filter(search_results_filter.clone().into());
            ui.set_catalog_genre_query(genre_query.clone().into());
            ui.set_catalog_studio_query(studio_query.into());
            ui.set_catalog_performer_query(performer_query.into());
            ui.set_performer_search_query(performer_search_query.into());
            ui.set_performer_letter(performer_letter.into());
            ui.set_performers_photo_only(performers_photo_only);
            ui.set_catalog_category_drilldown(drilldown);
            if is_search && !search_query.is_empty() {
                ui.set_is_catalog_search_results(true);
                ui.invoke_search_catalog(search_query.into());
                if ui.get_search_results_filter().as_str() != search_results_filter.as_str() {
                    ui.invoke_filter_search_results(search_results_filter.into());
                }
            } else {
                ui.set_is_catalog_search_results(false);
                if drilldown && !genre_query.is_empty() {
                    ui.invoke_set_catalog_text_filter("genre".into(), genre_query.into());
                } else {
                    ui.invoke_filter_category(category.into());
                }
            }
        }
        NavDestination::Channels => {
            ui.invoke_switch_screen("channels".into());
        }
        NavDestination::Settings => {
            ui.invoke_switch_screen("settings".into());
        }
        NavDestination::VideoDetails { id } => {
            ui.invoke_open_item_detail(id.into());
        }
        NavDestination::PerformerDetails { name } => {
            ui.invoke_open_performer_profile(name.into());
        }
        NavDestination::StudioDetails { name } => {
            ui.invoke_open_studio_profile(name.into());
        }
        NavDestination::Player { id } => {
            // Returning to the player must keep material, position and pause
            // state; only re-open media when the player no longer holds it.
            let matches_loaded = ctx
                .playback
                .current_playing_item
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|playing| playing.id == id);
            if matches_loaded && ui.get_has_active_media() {
                ui.set_active_screen("player".into());
                ui.invoke_focus_keys();
            } else if let Some(item) = ctx.find_catalog_item(&id) {
                crate::playback::start_item_playback_ctx(ui, ctx, item);
            } else {
                ui.invoke_switch_screen("home".into());
            }
        }
    }
    ctx.nav.is_navigating_back.store(false, Ordering::SeqCst);
}

/// Whether this screen switch may start the catalog's own refresh. A caller
/// that fetches one exact category right after switching arms the one-shot
/// latch, so the tab it is replacing is not requested twice. Any other target
/// drops the latch instead of silencing a later, unrelated visit to browse.
pub(super) fn take_browse_refresh_skip(
    nav: &crate::context::NavigationState,
    target_screen: &str,
) -> bool {
    if target_screen != "browse" {
        nav.skip_next_browse_refresh.store(false, Ordering::SeqCst);
        return false;
    }
    nav.skip_next_browse_refresh.swap(false, Ordering::SeqCst)
}

/// Screen switching and history back.
pub(super) fn install_screen_navigation_handlers(ui: &MainWindow, ctx: &AppContext) {
    let player = ctx.player.clone();
    let local_store = ctx.local_store.clone();
    let reporter = ctx.reporter.clone();
    let session_ctrl = ctx.session_ctrl.clone();
    let current_item = ctx.playback.current_playing_item.clone();

    {
        let weak = ui.as_weak();
        let player = player.clone();
        let local_store = local_store.clone();
        let reporter = reporter.clone();
        let session_ctrl = session_ctrl.clone();
        let current_item = current_item.clone();
        let ctx_switch = ctx.clone();
        ui.on_switch_screen(move |screen| {
            let Some(ui) = weak.upgrade() else { return };
            let current_screen = ui.get_active_screen();
            let returning_from_player =
                current_screen == "player" && ui.get_active_category() == "Random";
            if current_screen != screen {
                if current_screen == "browse" {
                    ui.invoke_cache_catalog_view();
                }
                ctx_switch.push_nav_destination(current_nav_destination(&ui, &ctx_switch));
            }
            if matches!(current_screen.as_str(), "home" | "browse" | "channels") {
                ui.set_last_content_screen(current_screen);
            }
            if ui.get_active_screen() == "player" && screen != "player" {
                crate::playback::stop_active_playback_for_navigation(
                    &ui,
                    player.as_deref(),
                    &reporter,
                    &session_ctrl,
                    &current_item,
                    Some(&ctx_switch.playback_quality_sink()),
                    Some(&ctx_switch.playback.seek),
                );
            }
            let target_screen = if screen == "player" && !ui.get_has_active_media() {
                let last = ui.get_last_content_screen();
                if last.is_empty() || last == "player" {
                    "home".into()
                } else {
                    last
                }
            } else {
                screen
            };

            let is_channels = target_screen == "channels";
            let is_home = target_screen == "home";
            let is_settings = target_screen == "settings";
            let is_browse = target_screen == "browse";
            let skip_browse_refresh =
                take_browse_refresh_skip(&ctx_switch.nav, target_screen.as_str());
            if target_screen == "player" {
                ui.set_player_controls_visible(true);
            }
            ui.set_active_screen(target_screen);
            refresh_recent_searches_for_context(&ui, &local_store);
            if is_channels {
                let current_cat = ui.get_active_channel_category();
                if !current_cat.is_empty() {
                    ui.invoke_select_channel_category(current_cat);
                } else if let Ok(Some(saved)) = local_store.get_selected_channel() {
                    ui.invoke_select_channel_category(saved.into());
                } else {
                    ui.invoke_refresh_channel_categories();
                }
            } else if is_home {
                ui.invoke_refresh_home();
            } else if is_browse {
                if !skip_browse_refresh && !ui.get_is_catalog_search_results() {
                    let was_navigating_back = returning_from_player
                        && ctx_switch
                            .nav
                            .is_navigating_back
                            .swap(true, Ordering::SeqCst);
                    ui.invoke_filter_category(ui.get_active_category());
                    if returning_from_player {
                        ctx_switch
                            .nav
                            .is_navigating_back
                            .store(was_navigating_back, Ordering::SeqCst);
                    }
                }
            } else if is_settings {
                ui.invoke_refresh_home_categories();
            }
        });
    }

    // 1b. Navigation Back (History Stack)
    {
        let weak = ui.as_weak();
        let player = player.clone();
        let reporter = reporter.clone();
        let session_ctrl = session_ctrl.clone();
        let current_item = current_item.clone();
        let ctx_nav = ctx.clone();
        ui.on_navigate_back(move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_active_screen() == "player" {
                crate::playback::stop_active_playback_for_navigation(
                    &ui,
                    player.as_deref(),
                    &reporter,
                    &session_ctrl,
                    &current_item,
                    Some(&ctx_nav.playback_quality_sink()),
                    Some(&ctx_nav.playback.seek),
                );
            }
            if let Some(dest) = ctx_nav.pop_nav_destination() {
                restore_nav_destination(&ui, &ctx_nav, dest);
            } else {
                let last = ui.get_last_content_screen();
                let target = if last.is_empty() || last == "player" {
                    "home".into()
                } else {
                    last
                };
                ui.invoke_switch_screen(target);
            }
        });
    }
}
