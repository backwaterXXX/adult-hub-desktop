//! Installers for the catalog browse, filter, performer and play callbacks.

use super::super::discovery::DiscoveryAction;
use super::super::items::{legacy_catalog_category, synthesize_item_from_id};
use super::super::search_context::{
    active_search_context, catalog_generation_is_current, refresh_recent_searches_for_context,
};
use super::super::state::{BrowsingHandlerState, CatalogPageState, CatalogSearchState};
use super::super::view_cache::{
    catalog_view_key, clear_saved_view_queries, evict_category_views, restore_catalog_view,
    save_catalog_view,
};
use super::super::*;
use super::CatalogBrowseDeps;
use super::fetch::{CategoryPageRequest, fetch_category_page};
use super::fetch::{category_loading_message, category_query, is_category_reclick_refresh};
use super::paging::install_catalog_paging_handlers;
use super::publish::apply_category_page;
use super::retry::install_page_retry_handler;

pub(crate) fn install_catalog_browse_handlers(
    ui: &MainWindow,
    ctx: &AppContext,
    state: &BrowsingHandlerState,
) {
    let deps = CatalogBrowseDeps::new(ctx, state);
    install_view_snapshot_handler(ui, &deps);
    install_category_selection_handlers(ui, &deps);
    install_page_retry_handler(ui);
    install_performer_match_handlers(ui, &deps);
    install_catalog_paging_handlers(ui, &deps);
    install_play_item_handler(ui, &deps);
}

/// Remembers the visible grid so returning to a tab does not refetch it.
pub(super) fn install_view_snapshot_handler(ui: &MainWindow, deps: &CatalogBrowseDeps) {
    let catalog_paging = deps.catalog_paging.clone();
    let cached_catalog = deps.cached_catalog.clone();
    let catalog_views = deps.catalog_views.clone();
    let catalog_generation = deps.catalog_generation.clone();
    let search_debounce_generation = deps.search_debounce_generation.clone();

    {
        let weak = ui.as_weak();
        let catalog_paging = catalog_paging.clone();
        let cached_catalog = cached_catalog.clone();
        let catalog_views = catalog_views.clone();
        let catalog_generation = catalog_generation.clone();
        let search_debounce_generation = search_debounce_generation.clone();
        ui.on_cache_catalog_view(move || {
            let Some(ui) = weak.upgrade() else { return };
            save_catalog_view(&ui, &catalog_paging, &cached_catalog, &catalog_views);
            catalog_generation.fetch_add(1, Ordering::SeqCst);
            search_debounce_generation.fetch_add(1, Ordering::SeqCst);
        });
    }
}

pub(super) fn make_category_filter_handler(
    deps: &CatalogBrowseDeps,
) -> Rc<dyn Fn(MainWindow, slint::SharedString, bool)> {
    let credential_store = deps.credential_store.clone();
    let local_store = deps.local_store.clone();
    let cached_catalog = deps.cached_catalog.clone();
    let catalog_generation = deps.catalog_generation.clone();
    let search_debounce_generation = deps.search_debounce_generation.clone();
    let performer_search_generation = deps.performer_search_generation.clone();
    let catalog_paging = deps.catalog_paging.clone();
    let catalog_views = deps.catalog_views.clone();
    let catalog_filters = deps.catalog_filters.clone();
    let ctx = deps.ctx.clone();
    let filter_category = move |ui: MainWindow,
                                cat: slint::SharedString,
                                save_current_view: bool| {
        let normalized = legacy_catalog_category(cat.as_str()).to_string();
        if normalized != cat.as_str() {
            ui.set_active_category(normalized.clone().into());
        }
        let cat = slint::SharedString::from(normalized);
        if cat != "Latest" {
            ui.set_catalog_category_drilldown(false);
        } else if !ui.get_catalog_category_drilldown() {
            ui.set_catalog_genre_query("".into());
            if let Ok(mut map) = catalog_filters.lock() {
                if let Some(f) = map.get_mut("Latest") {
                    f.genre.clear();
                }
            }
        }
        let restoring_random = cat == "Random" && ctx.nav.is_navigating_back.load(Ordering::SeqCst);
        let is_reclick_refresh = is_category_reclick_refresh(
            &cat,
            &ui.get_active_screen(),
            &ui.get_active_category(),
            ui.get_catalog_category_drilldown(),
            &ui.get_search_query(),
            restoring_random,
        );
        if is_reclick_refresh {
            evict_category_views(&catalog_views, &cat);
        } else if save_current_view && !restoring_random {
            save_catalog_view(&ui, &catalog_paging, &cached_catalog, &catalog_views);
        }
        performer_search_generation.fetch_add(1, Ordering::SeqCst);
        search_debounce_generation.fetch_add(1, Ordering::SeqCst);
        // Any (re)build starts without the previous failure banner: it is
        // set again below only when this request fails.
        ui.set_catalog_page_error("".into());
        if cat == "Channels" {
            catalog_generation.fetch_add(1, Ordering::SeqCst);
            ui.set_active_screen("channels".into());
            let current_cat = ui.get_active_channel_category();
            if !current_cat.is_empty() {
                ui.invoke_select_channel_category(current_cat);
            } else if let Ok(Some(saved)) = local_store.get_selected_channel() {
                ui.invoke_select_channel_category(saved.into());
            } else {
                ui.invoke_refresh_channel_categories();
            }
            return;
        }
        let performer_letter = ui.get_performer_letter().to_string();
        let performers_photo_only = ui.get_performers_photo_only();
        let query = category_query(
            &cat,
            ui.get_catalog_category_drilldown(),
            &ui.get_performer_search_query(),
            &ui.get_search_applied_query(),
        );
        ui.set_search_applied_query(query.clone().into());
        let search_context = active_search_context(&ui);
        let trimmed_q = query.trim();
        if !trimmed_q.is_empty() {
            let _ = local_store.add_search_query_context(&search_context, trimmed_q);
        }
        refresh_recent_searches_for_context(&ui, &local_store);
        let cat = cat.to_string();
        let mut filters = get_category_filters(&catalog_filters, &cat);
        if cat == "Performers" {
            filters.performer_letter = performer_letter.clone();
            filters.performer_photo_only = performers_photo_only;
            set_category_filters(&catalog_filters, &cat, filters.clone());
        }
        // The map is the single source of truth for every tab; persist it
        // whenever a view is (re)built so the next launch restores it.
        if let Ok(guard) = catalog_filters.lock() {
            save_catalog_filters(&local_store, &guard);
        }
        let library_id = local_store
            .get_setting("selected_library_id")
            .ok()
            .flatten()
            .unwrap_or_default();
        let target_page = CatalogPageState {
            category: cat.clone(),
            query: query.clone(),
            drilldown: cat == "Latest" && ui.get_catalog_category_drilldown(),
            library_id: library_id.clone(),
            filters: filters.clone(),
            ..CatalogPageState::default()
        };
        if let Some((request_id, cards)) = restore_catalog_view(
            &ui,
            &catalog_view_key(&target_page),
            &catalog_paging,
            &cached_catalog,
            &catalog_views,
            &catalog_generation,
            &search_debounce_generation,
        ) {
            if let Some(session) = credential_store.get().ok().flatten() {
                refresh_catalog_thumbnails_async(
                    ui.as_weak(),
                    cards,
                    session.access_token,
                    cached_catalog.clone(),
                    Some((catalog_generation.clone(), request_id)),
                );
            }
            return;
        }
        let request_id = catalog_generation.fetch_add(1, Ordering::SeqCst) + 1;
        ui.set_is_catalog_search_results(false);
        ui.set_search_error_message("".into());
        ui.set_search_results_filter("all".into());
        // A category listing has no pending channel section: leaving a search
        // that was abandoned before its stage B must not strand the spinner.
        ui.set_search_channels_loading(false);
        ui.set_is_loading_catalog(true);
        ui.set_is_loading_more(false);
        ui.set_catalog_has_more(false);
        ui.set_catalog_more_error("".into());
        // The grid, its counter and the cached page are replaced only once
        // the new page arrives: a failed first page must leave the previous
        // tiles in place instead of wiping them.
        ui.set_status(category_loading_message(&cat).into());
        ui.set_status_color(slint::Color::from_rgb_u8(154, 160, 180));
        let weak = ui.as_weak();
        sync_catalog_filters_to_ui(&ui, &cat, &filters);
        let request = CategoryPageRequest {
            category: cat,
            query,
            filters,
            performers_photo_only,
            performer_letter,
        };
        let page_state = target_page;
        // Clone per call: the worker consumes its own copies, which keeps the
        // enclosing callback an `Fn` instead of `FnOnce`.
        let ctx = ctx.clone();
        let credential_store = credential_store.clone();
        let local_store = local_store.clone();
        let cached_catalog = cached_catalog.clone();
        let catalog_paging = catalog_paging.clone();
        let catalog_generation = catalog_generation.clone();
        std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let cat_label = request.category.clone();
            // A page that costs several calls abandons them as soon as a newer
            // catalog request bumps the generation, instead of finishing work
            // whose result `apply_category_page` is going to throw away.
            let stale = {
                let generation = catalog_generation.clone();
                move || !catalog_generation_is_current(&generation, request_id)
            };
            let data = fetch_category_page(&ctx, &credential_store, &local_store, &request, &stale);
            slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    apply_category_page(
                        &ui,
                        data,
                        page_state,
                        started,
                        request_id,
                        &catalog_generation,
                        &catalog_paging,
                        &cached_catalog,
                        &cat_label,
                    );
                }
            })
            .ok();
        });
    };
    Rc::new(filter_category)
}

pub(super) fn install_category_selection_handlers(ui: &MainWindow, deps: &CatalogBrowseDeps) {
    let catalog_views = deps.catalog_views.clone();
    let filter_category = make_category_filter_handler(deps);
    install_discovery_section_handler(ui, deps, &filter_category);
    {
        let weak = ui.as_weak();
        let filter_category = filter_category.clone();
        ui.on_filter_category(move |cat| {
            let Some(ui) = weak.upgrade() else { return };
            filter_category(ui, cat, true);
        });
    }
    {
        let weak = ui.as_weak();
        let catalog_views = catalog_views.clone();
        let filter_category = filter_category.clone();
        ui.on_clear_catalog_search(move || {
            let Some(ui) = weak.upgrade() else { return };
            // Clear-search intentionally omits the transitional snapshot for
            // both scoped and global search results; returning to either view
            // refetches its contents after the query has been cleared.
            CatalogSearchState::cleared().apply(&ui);
            let category = ui.get_active_category();
            clear_saved_view_queries(&catalog_views, &category);
            filter_category(ui, category, false);
        });
    }
}

/// Opens the browse view a curated home row promised.
///
/// The row carries the exact filters its "Show more" must apply, so the full
/// list matches the row instead of silently widening it. The filters are
/// replaced for that tab (not merged with whatever the tab had before), which
/// keeps the visible chips and the request in agreement.
pub(super) fn install_discovery_section_handler(
    ui: &MainWindow,
    deps: &CatalogBrowseDeps,
    filter_category: &Rc<dyn Fn(MainWindow, slint::SharedString, bool)>,
) {
    let weak = ui.as_weak();
    let catalog_filters = deps.catalog_filters.clone();
    let local_store = deps.local_store.clone();
    let nav = deps.ctx.nav.clone();
    let filter_category = filter_category.clone();

    ui.on_open_discovery_section(move |_section_id, action_spec| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(action) = DiscoveryAction::from_spec(action_spec.as_str()) else {
            // A row restored from an older cache can carry an unreadable spec.
            // Doing nothing is better than opening an arbitrary list.
            log::warn!("Ignoring a discovery row with an unreadable action");
            return;
        };
        let category = legacy_catalog_category(&action.category).to_string();
        set_category_filters(&catalog_filters, &category, action.filters.clone());
        if let Ok(guard) = catalog_filters.lock() {
            save_catalog_filters(&local_store, &guard);
        }
        sync_catalog_filters_to_ui(&ui, &category, &action.filters);
        // The action always describes a plain list, never an open drill-down or
        // a stale search field.
        ui.set_catalog_category_drilldown(false);
        ui.set_search_query("".into());
        ui.set_search_applied_query("".into());
        ui.set_active_category(category.as_str().into());
        // Switching to the screen would refresh the tab already on it, and the
        // call below asks for this category with these filters: one page, not
        // two identical catalog requests.
        nav.skip_next_browse_refresh.store(true, Ordering::SeqCst);
        ui.invoke_switch_screen("browse".into());
        filter_category(ui, category.as_str().into(), true);
    });
}

/// Applies the performer letter, photo-only and name filters locally so paging
/// and the underlying cache stay intact.
pub(super) fn install_performer_match_handlers(ui: &MainWindow, deps: &CatalogBrowseDeps) {
    let local_store = deps.local_store.clone();
    let cached_catalog = deps.cached_catalog.clone();
    let catalog_generation = deps.catalog_generation.clone();
    let catalog_paging = deps.catalog_paging.clone();
    let performer_search_generation = deps.performer_search_generation.clone();
    let credential_store = deps.credential_store.clone();

    {
        let weak = ui.as_weak();
        let cached_catalog = cached_catalog.clone();
        let catalog_generation = catalog_generation.clone();
        let catalog_paging = catalog_paging.clone();
        let credential_store = credential_store.clone();
        ui.on_update_performer_filter(move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_active_category() != "Performers" {
                return;
            }

            let request_id = catalog_generation.fetch_add(1, Ordering::SeqCst) + 1;
            catalog_paging
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .loading_more = false;
            ui.set_is_loading_more(false);
            ui.set_catalog_more_error("".into());
            let items = cached_catalog
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let filtered = filter_performer_results(
                &items,
                &ui.get_performer_letter(),
                ui.get_performers_photo_only(),
                &ui.get_performer_search_query(),
            );
            let session = credential_store.get().ok().flatten();
            let cards = filtered
                .iter()
                .map(|item| {
                    session.as_ref().map_or_else(
                        || tv_item_to_card(item),
                        |session| tv_item_to_card_for_server(item, &session.server_url),
                    )
                })
                .collect::<Vec<_>>();
            set_catalog(&ui, cards.clone());
            ui.set_catalog_total_count(cards.len() as i32);
            ui.set_catalog_count_is_filtered(false);

            if let Some(session) = session {
                refresh_catalog_thumbnails_async(
                    weak.clone(),
                    cards,
                    session.access_token,
                    Arc::new(Mutex::new(filtered)),
                    Some((catalog_generation.clone(), request_id)),
                );
            }
        });
    }

    // Keep performer name searches responsive while avoiding a server
    // request for every keystroke. The list is filtered locally immediately;
    // this callback fetches server matches after typing pauses.
    {
        let weak = ui.as_weak();
        let performer_search_generation = performer_search_generation.clone();
        let local_store = local_store.clone();
        ui.on_request_performer_search(move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_active_category() != "Performers" {
                return;
            }
            let scheduled_query = ui.get_performer_search_query().to_string();
            let request_id = performer_search_generation.fetch_add(1, Ordering::SeqCst) + 1;
            let generation = performer_search_generation.clone();
            let local_store = local_store.clone();
            let weak = weak.clone();
            std::thread::spawn(move || {
                std::thread::sleep(SEARCH_DEBOUNCE_DELAY);
                if generation.load(Ordering::SeqCst) != request_id {
                    return;
                }
                let _ = slint::invoke_from_event_loop(move || {
                    if generation.load(Ordering::SeqCst) != request_id {
                        return;
                    }
                    if let Some(ui) = weak.upgrade()
                        && ui.get_active_category() == "Performers"
                        && ui.get_performer_search_query().as_str() == scheduled_query
                    {
                        let trimmed = scheduled_query.trim();
                        if !trimmed.is_empty() {
                            let _ = local_store.add_search_query_context("performers", trimmed);
                            refresh_recent_searches_for_context(&ui, &local_store);
                        }
                        ui.invoke_filter_category("Performers".into());
                    }
                });
            });
        });
    }
}

/// Routes a clicked card to the detail screen, a profile or the player.
pub(super) fn install_play_item_handler(ui: &MainWindow, deps: &CatalogBrowseDeps) {
    let cached_catalog = deps.cached_catalog.clone();

    {
        let weak = ui.as_weak();
        let ctx_play = deps.ctx.clone();
        ui.on_play_item(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let id = id.to_string();

            // Locate via find_catalog_item or synthesize TvItem
            let target_item = ctx_play.find_catalog_item(&id).unwrap_or_else(|| {
                synthesize_item_from_id(&id).unwrap_or_else(|| TvItem {
                    id: id.clone(),
                    title: Path::new(&id)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| id.clone()),
                    ..Default::default()
                })
            });

            if target_item
                .genres
                .iter()
                .any(|tag| tag == "__adult_hub_genre")
            {
                ui.invoke_open_item_detail(target_item.id.into());
                return;
            }

            if target_item
                .genres
                .iter()
                .any(|tag| tag == "__adult_hub_performer")
            {
                let performer_key = if !target_item.id.is_empty() {
                    target_item.id.clone()
                } else {
                    format!("name:{}", target_item.title)
                };
                ui.invoke_open_performer_profile(performer_key.into());
                return;
            }
            if target_item
                .genres
                .iter()
                .any(|tag| tag == "__adult_hub_studio")
            {
                ui.invoke_open_studio_profile(target_item.title.into());
                return;
            }

            ctx_play.set_playback_context(
                cached_catalog
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone(),
            );
            crate::playback::start_item_playback_with_resume_ctx(&ui, &ctx_play, target_item, None);
        });
    }
}
