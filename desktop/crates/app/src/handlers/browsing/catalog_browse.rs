//! Catalog paging and browse: page fetch/apply, the paging gate, and the
//! browse/paging/play installers. Shared catalog state stays in `super`.
use super::*;

use super::fetch::get_catalog_page_with_empty_page_fetch;

use super::items::{legacy_catalog_category, reported_catalog_total, synthesize_item_from_id};
use super::search_context::{
    active_search_context, card_matches_search_filter, catalog_generation_is_current,
    refresh_recent_searches_for_context, search_result_counts, set_search_sections,
};
use super::state::{
    BrowsingHandlerState, CatalogPageState, CatalogSearchState, CatalogViewSnapshot,
};
use super::view_cache::{
    catalog_view_key, clear_saved_view_queries, restore_catalog_view, save_catalog_view,
};

/// The count the grid reports for a freshly fetched page. While more pages
/// exist the server total is authoritative; on the last page only the loaded
/// cards can be counted.
pub(crate) fn catalog_total_for_page(has_more: bool, server_total: usize, loaded: usize) -> usize {
    if has_more { server_total } else { loaded }
}

/// Handles the catalog browse callbacks share. Every field is a cheap
/// `Arc`/`Rc` clone, so the bundle can be captured by value.
struct CatalogBrowseDeps {
    ctx: AppContext,
    local_store: Arc<LocalStore>,
    credential_store: Arc<adult_hub_storage::CredentialStore>,
    cached_catalog: Arc<Mutex<Vec<TvItem>>>,
    catalog_generation: Arc<AtomicU64>,
    search_debounce_generation: Arc<AtomicU64>,
    performer_search_generation: Arc<AtomicU64>,
    catalog_paging: Arc<Mutex<CatalogPageState>>,
    catalog_views: Rc<RefCell<std::collections::HashMap<String, CatalogViewSnapshot>>>,
    catalog_filters: Arc<Mutex<std::collections::HashMap<String, CatalogFilters>>>,
}

impl CatalogBrowseDeps {
    fn new(ctx: &AppContext, state: &BrowsingHandlerState) -> Self {
        Self {
            ctx: ctx.clone(),
            local_store: ctx.local_store.clone(),
            credential_store: ctx.credential_store.clone(),
            cached_catalog: ctx.catalog.cached_catalog.clone(),
            catalog_generation: state.catalog_generation.clone(),
            search_debounce_generation: state.search_debounce_generation.clone(),
            performer_search_generation: state.performer_search_generation.clone(),
            catalog_paging: state.catalog_paging.clone(),
            catalog_views: state.catalog_views.clone(),
            catalog_filters: state.catalog_filters.clone(),
        }
    }
}

pub(super) fn install_catalog_browse_handlers(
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
fn install_view_snapshot_handler(ui: &MainWindow, deps: &CatalogBrowseDeps) {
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

/// Query applied when a tab opens. Only the searchable tabs carry the user's
/// query; every other section starts unfiltered.
pub(crate) fn category_query(
    category: &str,
    drilldown: bool,
    performer_search_query: &str,
    applied_query: &str,
) -> String {
    match category {
        "Performers" => performer_search_query.to_string(),
        "Studios" | "Categories" | "Favorites" | "Watch History" | "Continue Watching"
        | "Resume" => applied_query.to_string(),
        "Latest" if drilldown => applied_query.to_string(),
        _ => String::new(),
    }
}

/// Clicking the tab that is already showing refreshes it instead of restoring
/// the snapshot the click was meant to leave; "Random" always reshuffles.
pub(crate) fn is_category_reclick_refresh(
    category: &str,
    active_screen: &str,
    active_category: &str,
    drilldown: bool,
    search_query: &str,
) -> bool {
    category == "Random"
        || (active_screen == "browse"
            && active_category == category
            && !drilldown
            && search_query.is_empty())
}

/// Status line shown while the first page of a tab is loading.
pub(crate) fn category_loading_message(category: &str) -> &'static str {
    match category {
        "Performers" => "Loading performers…",
        "Random" => "Loading random titles…",
        "Studios" => "Loading studios…",
        "Categories" => "Loading categories…",
        "Continue Watching" | "Resume" => "Loading continue watching…",
        "Favorites" => "Loading favorites…",
        "Watch History" => "Loading watch history…",
        _ => "Loading library…",
    }
}

/// Builds the tab switch shared by `filter_category` and the clear-search reset.
/// Everything one catalog page fetch needs, bundled so the worker stays short.
struct CategoryPageRequest {
    category: String,
    query: String,
    filters: CatalogFilters,
    performers_photo_only: bool,
    performer_letter: String,
}

/// One fetched page plus the auth material the UI needs afterwards.
struct CategoryPageData {
    raw_items: Vec<TvItem>,
    display_items: Vec<TvItem>,
    next_start: usize,
    total_count: usize,
    has_more: bool,
    supplemental_total: usize,
    image_server: Option<String>,
    token_for_refresh: Option<String>,
    is_unauth: bool,
    error_message: Option<String>,
}

/// Runs on a worker thread: session lookup, a single token refresh on 401,
/// paging, then the studio/performer post-filters.
fn fetch_category_page(
    ctx: &AppContext,
    credential_store: &adult_hub_storage::CredentialStore,
    local_store: &LocalStore,
    request: &CategoryPageRequest,
) -> CategoryPageData {
    let cat = request.category.as_str();
    let query = request.query.as_str();
    let performers_photo_only = request.performers_photo_only;
    let mut is_unauth = false;
    let mut image_auth = None;
    let mut error_message: Option<String> = None;
    let (raw_items, next_start, total_count, has_more, supplemental_total) =
        if let Some(mut session) = credential_store.get().ok().flatten() {
            image_auth = Some((session.server_url.clone(), session.access_token.clone()));
            let mut result = get_catalog_page_with_empty_page_fetch(
                &session,
                local_store,
                cat,
                query,
                0,
                request.filters.clone(),
                performers_photo_only,
            );
            // The access token lives 15 minutes. Refresh it once and retry
            // before showing the login modal.
            if result
                .as_ref()
                .err()
                .is_some_and(CatalogError::is_unauthorized)
                && crate::download::refresh_adult_hub_session_if_current(ctx, &session.access_token)
                    .is_ok()
                && let Some(updated) = credential_store.get().ok().flatten()
            {
                session = updated;
                image_auth = Some((session.server_url.clone(), session.access_token.clone()));
                result = get_catalog_page_with_empty_page_fetch(
                    &session,
                    local_store,
                    cat,
                    query,
                    0,
                    request.filters.clone(),
                    performers_photo_only,
                );
            }
            match result {
                Ok(page) => (
                    page.items,
                    page.next_start,
                    page.total_count,
                    page.has_more,
                    page.supplemental_total,
                ),
                Err(error) => {
                    is_unauth = error.is_unauthorized();
                    error_message = Some(error.to_string());
                    (Vec::new(), 0, 0, false, 0)
                }
            }
        } else {
            (Vec::new(), 0, 0, false, 0)
        };
    let raw_items = if cat == "Studios" {
        crate::catalog::aggregate_studio_items(raw_items)
    } else {
        raw_items
    };
    let raw_items = filter_catalog_items(raw_items, local_store);
    let display_items = if cat == "Performers" {
        filter_performer_results(
            &raw_items,
            &request.performer_letter,
            performers_photo_only,
            query,
        )
    } else {
        raw_items.clone()
    };
    let (image_server, token_for_refresh) = match image_auth {
        Some((server, token)) => (Some(server), Some(token)),
        None => (None, None),
    };
    CategoryPageData {
        raw_items,
        display_items,
        next_start,
        total_count,
        has_more,
        supplemental_total,
        image_server,
        token_for_refresh,
        is_unauth,
        error_message,
    }
}

/// Publishes a fetched page: caches first, then the grid and its counters, so
/// the UI never shows a total that belongs to a different page.
fn apply_category_page(
    ui: &MainWindow,
    data: CategoryPageData,
    mut page_state: CatalogPageState,
    started: std::time::Instant,
    request_id: u64,
    catalog_generation: &Arc<AtomicU64>,
    catalog_paging: &Arc<Mutex<CatalogPageState>>,
    cached_catalog: &Arc<Mutex<Vec<TvItem>>>,
    cat_label: &str,
) {
    if !catalog_generation_is_current(catalog_generation, request_id) {
        return;
    }
    let publish = page_publish_action(data.error_message.as_deref());
    if let PagePublish::Keep { error } = publish {
        // A failed first page keeps whatever is already on screen (grid, total
        // and the paging state that belongs to it) and only installs the
        // failure state below, so the user gets the banner's Retry instead of
        // an empty list.
        let error = error.to_string();
        let outcome = page_failure_outcome();
        {
            let mut paging = catalog_paging
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            paging.loading_more = outcome.loading_more;
            // No further pages may be appended to a grid whose page failed:
            // scrolling stays inert until a page actually loads.
            paging.has_more = outcome.has_more;
        }
        ui.set_is_loading_more(outcome.loading_more);
        ui.set_is_loading_catalog(outcome.loading_catalog);
        ui.set_catalog_page_error(error.clone().into());
        ui.set_status(format!("Catalog error: {error}").into());
        ui.set_status_color(slint::Color::from_rgb_u8(240, 100, 100));
        crate::log_debug(&format!(
            "catalog [{cat_label}]: first page failed in {} ms",
            started.elapsed().as_millis()
        ));
        log_first_page_failure(&page_state, 0, &error);
        if data.is_unauth {
            crate::playback::show_session_expired_prompt(ui);
        }
        return;
    }
    if publish.clears_page_error() {
        ui.set_catalog_page_error("".into());
    }
    // A local facet drops rows the server counted, so the server total no
    // longer describes the cards on screen and the counter must say so.
    let local_facets = page_state.filters.duration != 0 || page_state.filters.unwatched;
    *cached_catalog
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = data.raw_items;
    page_state.next_start = data.next_start;
    page_state.has_more = data.has_more;
    page_state.loading_more = false;
    page_state.supplemental_total = data.supplemental_total;
    *catalog_paging
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = page_state;
    let cards = data
        .display_items
        .iter()
        .map(|item| {
            data.image_server.as_ref().map_or_else(
                || tv_item_to_card(item),
                |server| tv_item_to_card_for_server(item, server),
            )
        })
        .collect::<Vec<_>>();
    set_catalog(ui, cards.clone());
    ui.set_catalog_has_more(data.has_more);
    let reported_total = catalog_total_for_page(data.has_more, data.total_count, cards.len());
    ui.set_catalog_total_count(reported_total as i32);
    let count = catalog_count_label(cards.len(), data.total_count, local_facets);
    ui.set_catalog_count_is_filtered(count.is_filtered());
    ui.set_is_loading_more(false);
    ui.set_is_loading_catalog(false);
    crate::log_debug(&format!(
        "catalog [{cat_label}]: {} card(s), counter {} ({reported_total} reported total) in {} ms",
        cards.len(),
        count.describe(),
        started.elapsed().as_millis()
    ));
    ui.set_status("Ready".into());
    ui.set_status_color(slint::Color::from_rgb_u8(140, 200, 160));
    if let Some(token) = data.token_for_refresh {
        refresh_catalog_thumbnails_async(
            ui.as_weak(),
            cards,
            token,
            cached_catalog.clone(),
            Some((catalog_generation.clone(), request_id)),
        );
    }
    if data.is_unauth {
        crate::playback::show_session_expired_prompt(ui);
    }
}

/// Support-facing line for a failed first page: which tab, query, offset and
/// facets were requested. Values are redacted (URLs, ids, titles) before they
/// reach the startup log, and tokens/headers are never part of it.
fn log_first_page_failure(page: &CatalogPageState, start_index: usize, error: &str) {
    let facet = |value: &str| {
        if value.trim().is_empty() {
            "<none>".to_string()
        } else {
            value.trim().to_string()
        }
    };
    let query = facet(&page.query);
    let message = format!(
        "catalog first page failed: category={}, query={query}, start_index={start_index}, \
         sort={}, descending={}, quality={}, duration={}, unwatched={}, genre={}, studio={}, \
         performer={}, error={error}",
        page.category,
        page.filters.sort,
        page.filters.descending,
        page.filters.quality.query().unwrap_or("all"),
        page.filters.duration,
        page.filters.unwatched,
        facet(&page.filters.genre),
        facet(&page.filters.studio),
        facet(&page.filters.performer),
    );
    let redacted = crate::diagnostics::redact(&message);
    log::error!(target: "catalog", "{redacted}");
    // Always land in startup.log, not only under --debug: this is the line a
    // bug report needs.
    crate::log_startup(&redacted);
}

/// Retries a failed first page through the normal category switch, so query,
/// filters, cache key and request generation behave like a fresh tab open.
fn install_page_retry_handler(ui: &MainWindow) {
    let weak = ui.as_weak();
    ui.on_retry_catalog_page(move || {
        let Some(ui) = weak.upgrade() else { return };
        let gate = page_retry_gate(
            ui.get_catalog_page_error().as_str(),
            true,
            ui.get_is_loading_catalog(),
        );
        if gate != PageRetryGate::Proceed {
            return;
        }
        ui.invoke_filter_category(ui.get_active_category());
    });
}

fn make_category_filter_handler(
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
    let filter_category =
        move |ui: MainWindow, cat: slint::SharedString, save_current_view: bool| {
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
            let is_reclick_refresh = is_category_reclick_refresh(
                &cat,
                &ui.get_active_screen(),
                &ui.get_active_category(),
                ui.get_catalog_category_drilldown(),
                &ui.get_search_query(),
            );
            if is_reclick_refresh {
                catalog_views
                    .borrow_mut()
                    .retain(|k, _| !k.starts_with(cat.as_str()));
            } else if save_current_view {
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
                let data = fetch_category_page(&ctx, &credential_store, &local_store, &request);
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

fn install_category_selection_handlers(ui: &MainWindow, deps: &CatalogBrowseDeps) {
    let catalog_views = deps.catalog_views.clone();
    let filter_category = make_category_filter_handler(deps);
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

/// Applies the performer letter, photo-only and name filters locally so paging
/// and the underlying cache stay intact.
fn install_performer_match_handlers(ui: &MainWindow, deps: &CatalogBrowseDeps) {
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

/// Outcome of a `load_more_catalog` request before any network work starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoadMoreGate {
    /// A failure banner is showing and this was not an explicit Retry click.
    Failed,
    /// A page request is already in flight.
    InFlight,
    /// The catalog holds no further pages.
    Exhausted,
    /// The next page may be fetched.
    Proceed,
}

/// Gates the prefetch. Only the banner's Retry bypasses the failure gate and
/// the exhausted flag, so scroll-driven calls cannot hammer a broken endpoint.
pub(crate) fn load_more_gate(
    more_error: &str,
    force_retry: bool,
    loading_more: bool,
    has_more: bool,
) -> LoadMoreGate {
    if !more_error.is_empty() && !force_retry {
        return LoadMoreGate::Failed;
    }
    if loading_more {
        return LoadMoreGate::InFlight;
    }
    if !has_more && !force_retry {
        return LoadMoreGate::Exhausted;
    }
    LoadMoreGate::Proceed
}

/// What a finished first-page request does to the grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PagePublish<'a> {
    /// Replace the grid with the fetched page.
    Replace,
    /// Keep the tiles already on screen and surface this message with a Retry.
    Keep { error: &'a str },
}

impl PagePublish<'_> {
    /// A page that replaces the grid also retires the previous failure banner,
    /// so a successful Retry clears it.
    pub(crate) fn clears_page_error(&self) -> bool {
        matches!(self, PagePublish::Replace)
    }
}

/// A failed first page must not wipe the grid: the user keeps the previous
/// tiles and gets the message plus a Retry instead of an empty list.
pub(crate) fn page_publish_action(error: Option<&str>) -> PagePublish<'_> {
    match error.map(str::trim) {
        Some(message) if !message.is_empty() => PagePublish::Keep { error: message },
        _ => PagePublish::Replace,
    }
}

/// Outcome of a "retry the current catalog page" request before any work runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PageRetryGate {
    /// No first-page error is showing, or this was not an explicit Retry click.
    NoRetry,
    /// A page request is already in flight.
    InFlight,
    /// The current category may be refetched.
    Proceed,
}

/// Only the banner's Retry refetches a failed page, and never while another
/// page request is running: scroll-driven or automatic callers cannot retry.
pub(crate) fn page_retry_gate(error: &str, force_retry: bool, loading: bool) -> PageRetryGate {
    if error.trim().is_empty() || !force_retry {
        return PageRetryGate::NoRetry;
    }
    if loading {
        return PageRetryGate::InFlight;
    }
    PageRetryGate::Proceed
}

/// What the catalog header may truthfully say about the rows on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CatalogCount {
    /// The server total describes the same filter, so "x of y" is honest.
    Exact { loaded: usize, total: usize },
    /// A local facet dropped rows the server counted; only "x+" is truthful.
    Approximate { loaded: usize },
    /// Nothing loaded: no counter at all.
    Empty,
}

impl CatalogCount {
    /// True when the server total no longer describes the rows on screen.
    pub(crate) fn is_filtered(&self) -> bool {
        matches!(self, Self::Approximate { .. })
    }

    /// Counter as a support line: which variant the header showed, so a report
    /// can be matched against a screenshot.
    pub(crate) fn describe(&self) -> String {
        match *self {
            Self::Exact { loaded, total } => format!("{loaded} of {total}"),
            Self::Approximate { loaded } => format!("{loaded}+"),
            Self::Empty => "0".to_string(),
        }
    }
}

/// The counter must never claim knowledge the filter destroyed. With an active
/// local facet the server total counts rows that were thrown away, so it is
/// replaced by the loaded rows ("12+"). A server total below the loaded rows
/// would otherwise render "12 of 5", so it is clamped.
pub(crate) fn catalog_count_label(
    loaded_visible: usize,
    server_total: usize,
    local_facets: bool,
) -> CatalogCount {
    if loaded_visible == 0 {
        return CatalogCount::Empty;
    }
    if local_facets {
        return CatalogCount::Approximate {
            loaded: loaded_visible,
        };
    }
    CatalogCount::Exact {
        loaded: loaded_visible,
        total: server_total.max(loaded_visible),
    }
}

/// The view state a failed first page installs: the tiles stay on screen, but
/// nothing may look in flight and no further page may be appended to a list
/// that never loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PageFailureOutcome {
    pub(crate) keep_tiles: bool,
    pub(crate) loading_catalog: bool,
    pub(crate) loading_more: bool,
    pub(crate) has_more: bool,
}

/// Single source of truth for what a failed first page changes.
pub(crate) fn page_failure_outcome() -> PageFailureOutcome {
    PageFailureOutcome {
        keep_tiles: true,
        loading_catalog: false,
        loading_more: false,
        has_more: false,
    }
}

/// Appends a fetched page to the browse cache, skipping records earlier pages
/// already delivered, then re-aggregates studios so the grid keeps one card per
/// studio.
pub(crate) fn merge_browse_page(category: &str, cached: &mut Vec<TvItem>, page_items: Vec<TvItem>) {
    let mut seen = cached
        .iter()
        .map(|item| item.id.clone())
        .collect::<std::collections::HashSet<_>>();
    for item in page_items {
        if seen.insert(item.id.clone()) {
            cached.push(item);
        }
    }
    if category == "Studios" {
        *cached = crate::catalog::aggregate_studio_items(std::mem::take(cached));
    }
}

/// Loads additional pages for the currently visible catalog or search result.
fn install_catalog_paging_handlers(ui: &MainWindow, deps: &CatalogBrowseDeps) {
    let credential_store = deps.credential_store.clone();
    let local_store = deps.local_store.clone();
    let cached_catalog = deps.cached_catalog.clone();
    let catalog_generation = deps.catalog_generation.clone();
    let catalog_paging = deps.catalog_paging.clone();

    {
        let weak = ui.as_weak();
        let credential_store = credential_store.clone();
        let local_store = local_store.clone();
        let cached_catalog = cached_catalog.clone();
        let catalog_generation = catalog_generation.clone();
        let catalog_paging = catalog_paging.clone();
        let force_retry = Rc::<std::cell::Cell<bool>>::new(std::cell::Cell::new(false));
        let retry_weak = weak.clone();
        let retry_flag = force_retry.clone();
        ui.on_retry_load_more_catalog(move || {
            if let Some(ui) = retry_weak.upgrade() {
                ui.set_catalog_more_error("".into());
                retry_flag.set(true);
                ui.invoke_load_more_catalog();
            }
        });
        let force_retry = force_retry.clone();
        ui.on_load_more_catalog(move || {
            let Some(ui) = weak.upgrade() else { return };
            // An explicit Retry click clears the failure banner; scroll-driven
            // calls must not slip past the "stop until retried" gate below.
            let force_retry = force_retry.replace(false);
            let gate = {
                let page_state = catalog_paging
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                load_more_gate(
                    ui.get_catalog_more_error().as_str(),
                    force_retry,
                    page_state.loading_more,
                    page_state.has_more,
                )
            };
            if gate != LoadMoreGate::Proceed {
                return;
            }
            let requested_page = {
                let mut page_state = catalog_paging
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                page_state.has_more = true;
                page_state.loading_more = true;
                page_state.clone()
            };

            ui.set_is_loading_more(true);
            let request_id = catalog_generation.load(Ordering::SeqCst);
            let weak = weak.clone();
            let credential_store = credential_store.clone();
            let local_store = local_store.clone();
            let cached_catalog = cached_catalog.clone();
            let catalog_generation = catalog_generation.clone();
            let catalog_paging = catalog_paging.clone();
            let performer_photo_only = ui.get_performers_photo_only();

            std::thread::spawn(move || {
                let result = credential_store
                    .get()
                    .ok()
                    .flatten()
                    .ok_or_else(|| CatalogError::Api("Sign in to load more items".into()))
                    .and_then(|session| {
                        get_catalog_page_with_empty_page_fetch(
                            &session,
                            &local_store,
                            &requested_page.category,
                            &requested_page.query,
                            requested_page.next_start,
                            requested_page.filters.clone(),
                            performer_photo_only,
                        )
                        .map(|page| (page, session.server_url, session.access_token))
                    });

                slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    if !catalog_generation_is_current(&catalog_generation, request_id) {
                        return;
                    }

                    match result {
                        Ok((page, server_url, token)) => {
                            let supplemental_total = requested_page.supplemental_total;
                            let is_search = requested_page.is_search;
                            let items = {
                                let mut cached = cached_catalog
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                merge_browse_page(
                                    &requested_page.category,
                                    &mut cached,
                                    page.items,
                                );
                                filter_catalog_items(cached.clone(), &local_store)
                            };
                            *cached_catalog
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner) = items.clone();
                            let display_items = if requested_page.category == "Performers" {
                                filter_performer_results(
                                    &items,
                                    &ui.get_performer_letter(),
                                    ui.get_performers_photo_only(),
                                    &ui.get_performer_search_query(),
                                )
                            } else {
                                items.clone()
                            };
                            let cards = display_items
                                .iter()
                                .map(|item| tv_item_to_card_for_server(item, &server_url))
                                .collect::<Vec<_>>();

                            let is_studios = requested_page.category == "Studios";
                            let requested_query = requested_page.query.clone();
                            // Same counter rule as the first page: a local
                            // facet makes the server total meaningless.
                            let appended_local_facets = requested_page.filters.duration != 0
                                || requested_page.filters.unwatched;
                            *catalog_paging
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                                CatalogPageState {
                                    next_start: page.next_start,
                                    has_more: page.has_more,
                                    loading_more: false,
                                    ..requested_page
                                };
                            // A typed search tab holds only its own type, so
                            // append the matching subset of this mixed page;
                            // cached_catalog keeps everything for the All tab.
                            let display_cards = if is_search {
                                let filter = ui.get_search_results_filter();
                                cards
                                    .iter()
                                    .filter(|card| card_matches_search_filter(card, &filter))
                                    .cloned()
                                    .collect::<Vec<_>>()
                            } else {
                                cards.clone()
                            };
                            ui.set_catalog_anchor_pending(true);
                            append_catalog_page(&ui, display_cards.clone());
                            let mut reported_total = reported_catalog_total(
                                is_search,
                                is_studios,
                                &requested_query,
                                page.has_more,
                                page.total_count + supplemental_total,
                                cards.len(),
                            );
                            if is_search {
                                let (
                                    movie_count,
                                    performer_count,
                                    studio_count,
                                    tag_count,
                                    channel_count,
                                ) = search_result_counts(&items);
                                ui.set_search_movie_count(movie_count as i32);
                                ui.set_search_performer_count(performer_count as i32);
                                ui.set_search_studio_count(studio_count as i32);
                                ui.set_search_tag_count(tag_count as i32);
                                ui.set_search_channel_count(channel_count as i32);
                                ui.set_search_all_has_more(page.has_more);
                                ui.set_search_movie_total(
                                    ui.get_search_movie_total().max(page.total_count as i32),
                                );
                                let aggregate = ui.get_search_movie_total()
                                    + ui.get_search_performer_total()
                                    + ui.get_search_studio_total()
                                    + ui.get_search_tag_total()
                                    + ui.get_search_channel_total();
                                ui.set_search_all_total_count(aggregate);
                                // The flat tab must report its own type total;
                                // the aggregate belongs to the "All" tab.
                                reported_total = match ui.get_search_results_filter().as_str() {
                                    "movies" => ui.get_search_movie_total(),
                                    "performers" => ui.get_search_performer_total(),
                                    "studios" => ui.get_search_studio_total(),
                                    "tags" => ui.get_search_tag_total(),
                                    "channels" => ui.get_search_channel_total(),
                                    _ => aggregate,
                                };
                                if ui.get_search_results_filter() == "all" {
                                    set_search_sections(&ui, &cards);
                                }
                            }
                            ui.set_catalog_has_more(page.has_more);
                            ui.set_catalog_more_error("".into());
                            ui.set_catalog_total_count(reported_total);
                            ui.set_catalog_count_is_filtered(appended_local_facets);
                            ui.set_is_loading_more(false);
                            refresh_catalog_thumbnails_async(
                                ui.as_weak(),
                                display_cards,
                                token,
                                cached_catalog.clone(),
                                Some((catalog_generation.clone(), request_id)),
                            );
                        }
                        Err(error) => {
                            let mut paging = catalog_paging
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            paging.loading_more = false;
                            // Stop the scroll-driven prefetch from hammering a
                            // failing endpoint: the banner's Retry is the only
                            // way back until the state changes.
                            paging.has_more = false;
                            drop(paging);
                            ui.set_catalog_has_more(false);
                            ui.set_is_loading_more(false);
                            // Keep the loaded cards; surface the failure at the
                            // end of the list with its own retry affordance.
                            let message = format!("Could not load more items: {error}");
                            log::warn!(target: "catalog", "{message}");
                            ui.set_catalog_more_error(message.into());
                        }
                    }
                })
                .ok();
            });
        });
    }
}

/// Routes a clicked card to the detail screen, a profile or the player.
fn install_play_item_handler(ui: &MainWindow, deps: &CatalogBrowseDeps) {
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
