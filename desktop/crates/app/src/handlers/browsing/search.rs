//! Catalog search: the debounced worker, its two-stage publish, and the
//! result-filter handler. Shared catalog state and helpers stay in `super`.
use super::*;

use super::fetch::{
    SearchSupplements, fetch_search_supplements, get_search_movies_page_at,
    merge_search_supplements, resolver_base_url_for,
};

use super::items::CatalogPage;
use super::search_context::{
    active_search_context, catalog_generation_is_current, search_result_counts,
    set_recent_searches, set_search_sections,
};
use super::state::{BrowsingHandlerState, CatalogPageState, CatalogViewSnapshot, SearchTypeTotals};
use super::view_cache::{catalog_view_key, restore_catalog_view, save_catalog_view};

/// Whether a search still has an audience. Both halves matter: the debounce
/// counter moves when a newer query replaces this one, and the catalog counter
/// moves when the user leaves the screen or picks another tab — which is the
/// case a plain debounce check cannot see, because those actions do not touch
/// the search field.
pub(super) fn search_is_stale(
    search_debounce_generation: &AtomicU64,
    debounce_id: u64,
    catalog_generation: &AtomicU64,
    request_id: u64,
) -> bool {
    search_debounce_generation.load(Ordering::SeqCst) != debounce_id
        || !catalog_generation_is_current(catalog_generation, request_id)
}

pub(super) fn install_search_handlers(
    ui: &MainWindow,
    ctx: &AppContext,
    state: &BrowsingHandlerState,
) {
    let weak = ui.as_weak();
    let deps = SearchHandlerDeps {
        ctx: ctx.clone(),
        catalog_generation: state.catalog_generation.clone(),
        search_debounce_generation: state.search_debounce_generation.clone(),
        catalog_paging: state.catalog_paging.clone(),
        catalog_views: state.catalog_views.clone(),
        catalog_filters: state.catalog_filters.clone(),
    };

    ui.on_search_catalog(move |query| {
        let Some(ui) = weak.upgrade() else { return };
        start_catalog_search(&ui, &deps, query.to_string());
    });
}

/// The shared catalog state a search runs against, held for the callback's life.
#[derive(Clone)]
struct SearchHandlerDeps {
    ctx: AppContext,
    catalog_generation: Arc<AtomicU64>,
    search_debounce_generation: Arc<AtomicU64>,
    catalog_paging: Arc<Mutex<CatalogPageState>>,
    catalog_views: Rc<RefCell<std::collections::HashMap<String, CatalogViewSnapshot>>>,
    catalog_filters: Arc<Mutex<std::collections::HashMap<String, CatalogFilters>>>,
}

/// Resets the search screen on the UI thread, then hands the fetch to a worker.
fn start_catalog_search(ui: &MainWindow, deps: &SearchHandlerDeps, raw_query: String) {
    let resolver = deps.ctx.resolver.clone();
    let local_store = deps.ctx.local_store.clone();
    let credential_store = deps.ctx.credential_store.clone();
    let cached_catalog = deps.ctx.catalog.cached_catalog.clone();
    let catalog_generation = deps.catalog_generation.clone();
    let search_debounce_generation = deps.search_debounce_generation.clone();
    let catalog_paging = deps.catalog_paging.clone();
    let catalog_filters = deps.catalog_filters.clone();
    let catalog_views = deps.catalog_views.clone();

    let query = raw_query.trim().to_string();
    let current_cat = ui.get_active_category().to_string();

    if apply_scoped_search(ui, &query, &local_store, &current_cat) {
        return;
    }

    save_catalog_view(ui, &catalog_paging, &cached_catalog, &catalog_views);
    ui.set_search_query(query.clone().into());
    // Search lists videos, so it applies the video ("Latest") filter
    // set — the same one the chips edit and the badge counts.
    let filters = get_category_filters(&catalog_filters, "Latest");
    sync_catalog_filters_to_ui(ui, "Latest", &filters);
    let library_id = local_store
        .get_setting("selected_library_id")
        .ok()
        .flatten()
        .unwrap_or_default();
    let target_page = CatalogPageState {
        category: "Latest".into(),
        is_search: !query.is_empty(),
        query: query.clone(),
        library_id,
        filters: filters.clone(),
        ..CatalogPageState::default()
    };
    if let Some((request_id, cards)) = restore_catalog_view(
        ui,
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
    ui.set_status("Searching library…".into());
    ui.set_status_color(slint::Color::from_rgb_u8(154, 160, 180));
    ui.set_catalog_total_count(0);
    ui.set_catalog_count_is_filtered(false);
    ui.set_is_loading_catalog(true);
    ui.set_is_catalog_search_results(!query.is_empty());
    ui.set_search_applied_query(query.clone().into());
    ui.set_search_error_message("".into());
    ui.set_search_all_has_more(false);
    ui.set_search_all_total_count(0);
    ui.set_search_results_filter("all".into());
    ui.set_search_movie_count(0);
    ui.set_search_performer_count(0);
    ui.set_search_studio_count(0);
    ui.set_search_tag_count(0);
    ui.set_search_channel_count(0);
    ui.set_search_movie_total(0);
    ui.set_search_performer_total(0);
    ui.set_search_studio_total(0);
    ui.set_search_tag_total(0);
    ui.set_search_channel_total(0);
    ui.set_search_channels_loading(!query.is_empty());
    ui.set_search_channel_error("".into());
    ui.set_focused_card_index(-1);
    let search_context = active_search_context(ui);
    let debounce_id = search_debounce_generation.fetch_add(1, Ordering::SeqCst) + 1;
    let request_id = catalog_generation.fetch_add(1, Ordering::SeqCst) + 1;
    ui.set_is_loading_more(false);
    ui.set_catalog_has_more(false);
    ui.set_catalog_total_count(0);
    ui.set_catalog_count_is_filtered(false);
    ui.set_catalog_more_error("".into());
    set_catalog(ui, Vec::new());
    set_search_sections(ui, &[]);

    let job = CatalogSearchJob {
        ctx: deps.ctx.clone(),
        weak: ui.as_weak(),
        resolver,
        credential_store,
        local_store,
        cached_catalog,
        catalog_generation,
        search_debounce_generation,
        catalog_paging,
        filters,
        query,
        search_context,
        request_id,
        debounce_id,
    };
    std::thread::spawn(move || run_catalog_search_worker(job));
}

/// One catalog search, owned by the thread that runs it.
struct CatalogSearchJob {
    ctx: AppContext,
    weak: slint::Weak<MainWindow>,
    resolver: Arc<adult_hub_client::ResolverClient>,
    credential_store: Arc<adult_hub_storage::CredentialStore>,
    local_store: Arc<LocalStore>,
    cached_catalog: Arc<Mutex<Vec<TvItem>>>,
    catalog_generation: Arc<AtomicU64>,
    search_debounce_generation: Arc<AtomicU64>,
    catalog_paging: Arc<Mutex<CatalogPageState>>,
    filters: CatalogFilters,
    query: String,
    search_context: String,
    request_id: u64,
    debounce_id: u64,
}

/// Waits out the debounce, then fetches stage A (catalog and taxonomy sources)
/// and stage B (resolver channels), publishing each stage as it lands.
fn run_catalog_search_worker(job: CatalogSearchJob) {
    let CatalogSearchJob {
        ctx,
        weak,
        resolver,
        credential_store,
        local_store,
        cached_catalog,
        catalog_generation,
        search_debounce_generation,
        catalog_paging,
        filters,
        query,
        search_context,
        request_id,
        debounce_id,
    } = job;
    let is_stale = || {
        search_is_stale(
            &search_debounce_generation,
            debounce_id,
            &catalog_generation,
            request_id,
        )
    };

    std::thread::sleep(SEARCH_DEBOUNCE_DELAY);
    if is_stale() {
        return;
    }
    if !query.is_empty() {
        let _ = local_store.add_search_query_context(&search_context, &query);
    }
    let recent_queries = local_store
        .get_search_history_context(&search_context, 8)
        .unwrap_or_default();

    let session = credential_store.get().ok().flatten();
    let image_server = session.as_ref().map(|session| session.server_url.clone());
    let token_for_refresh = session.as_ref().map(|session| session.access_token.clone());

    // Two-stage publish: the first call renders the movie page as
    // soon as stage A lands; the second re-renders once the slower
    // performer/studio/tag/channel sources have appended.
    let mut publish_deps = SearchPublishDeps {
        weak: weak.clone(),
        query: query.clone(),
        local_store: local_store.clone(),
        filters: filters.clone(),
        catalog_paging: catalog_paging.clone(),
        cached_catalog: cached_catalog.clone(),
        catalog_generation: catalog_generation.clone(),
        recent_queries: recent_queries.clone(),
        image_server: image_server.clone(),
        token_for_refresh: token_for_refresh.clone(),
        request_id,
    };

    let Some(session) = session else {
        publish_search_page(
            &publish_deps,
            search_payload_error("Sign in to Adult Hub before searching the catalog."),
        );
        return;
    };

    let resolver_url = resolver_base_url_for(&local_store, &session);
    let query_str = query.clone();

    // Spawn channel search in background (Stage B)
    let channel_handle = {
        let resolver = resolver.clone();
        let resolver_url = resolver_url.clone();
        let q = query_str.clone();
        let clean_term = q
            .trim()
            .strip_prefix("telegram:")
            .unwrap_or(q.trim())
            .to_string();
        std::thread::spawn(move || {
            resolver
                .search_with_timeout(
                    &resolver_url,
                    &clean_term,
                    "telegram",
                    CHANNEL_SEARCH_TIMEOUT,
                )
                .map(|videos| videos.into_iter().map(TvItem::from).collect::<Vec<_>>())
                .map_err(|e| {
                    crate::diagnostics::GLOBAL_LOG.w(
                        "Search",
                        &format!("Resolver channel search failed: {:?}", e),
                    );
                    e
                })
        })
    };

    // Stage A: query the catalog videos and taxonomy sources.
    let client = match AdultHubClient::new(&session.server_url) {
        Ok(client) => client.with_token(&session.access_token),
        Err(error) => {
            publish_search_page(
                &publish_deps,
                search_payload_error(format!("Could not initialize Adult Hub client: {error}")),
            );
            return;
        }
    };

    let mut stage_a_res = get_search_movies_page_at(&client, &query_str, &filters, 0);
    let mut refresh_rejected = false;
    if stage_a_res
        .as_ref()
        .err()
        .is_some_and(CatalogError::is_unauthorized)
        // A superseded search must not spend a shared session refresh on results
        // nobody will read.
        && !is_stale()
    {
        match crate::download::refresh_adult_hub_session_if_current(&ctx, &session) {
            Ok(updated) => {
                client.set_token(Some(updated.access_token.clone()));
                publish_deps.token_for_refresh = Some(updated.access_token);
                stage_a_res = get_search_movies_page_at(&client, &query_str, &filters, 0);
            }
            Err(error) => {
                refresh_rejected = error.requires_sign_in()
                    && ctx
                        .credential_store
                        .get()
                        .ok()
                        .flatten()
                        .is_some_and(|current| current.access_token == session.access_token);
            }
        }
    }
    let supplements = fetch_search_supplements(&client, &query_str, &is_stale);
    let people_opt = supplements.people;
    let studio_opt = supplements.studios;
    let tag_opt = supplements.tags;

    if is_stale() {
        return;
    }

    let mut stage_a_error = String::new();
    let movie_page = match stage_a_res {
        Ok(page) => page,
        Err(error) => {
            let failure = stage_a_failure(refresh_rejected);
            if failure.session_expired {
                publish_search_page(
                    &publish_deps,
                    SearchPublishPayload {
                        search_error_message: failure.message,
                        is_unauth: true,
                        ..Default::default()
                    },
                );
                return;
            }
            crate::diagnostics::GLOBAL_LOG
                .w("Search", &format!("Adult Hub search failed: {error}"));
            stage_a_error = failure.message;
            CatalogPage {
                random_seed: None,
                items: Vec::new(),
                total_count: 0,
                has_more: false,
                next_start: 0,
                supplemental_total: 0,
            }
        }
    };

    let supplements = SearchSupplements {
        people: people_opt,
        studios: studio_opt,
        tags: tag_opt,
        channels: None,
    };
    let mut totals = supplements.totals();
    totals.movie = movie_page.total_count;

    let mut stage_a_merged = TvItemsPage {
        items: movie_page.items.clone(),
        total_record_count: movie_page.total_count,
        start_index: 0,
    };
    let mut supplemental_total =
        merge_search_supplements(&mut stage_a_merged, supplements, &local_store);

    // Publish Stage A immediately: Performers, Studios, Movies, Tags appear simultaneously,
    // and Channels shows the compact loading spinner at the bottom
    publish_search_page(
        &publish_deps,
        search_page_payload(
            SearchStage::First,
            SearchStagePage {
                items: stage_a_merged.items.clone(),
                next_start: movie_page.next_start,
                has_more: movie_page.has_more,
                totals,
                supplemental_total,
                error: stage_a_error.clone(),
            },
        ),
    );

    // Stage B: Wait for channel videos from Resolver
    let channel_res = channel_handle
        .join()
        .unwrap_or(Err(adult_hub_client::ResolverError::Api(
            "Thread panicked".into(),
        )));
    if is_stale() {
        return;
    }

    match channel_res {
        Ok(channel_items) => {
            let channel_supplements = SearchSupplements {
                people: None,
                studios: None,
                tags: None,
                channels: Some(channel_items),
            };
            let channel_added =
                merge_search_supplements(&mut stage_a_merged, channel_supplements, &local_store);
            supplemental_total += channel_added;
            totals.channel = channel_added;

            publish_search_page(
                &publish_deps,
                search_page_payload(
                    SearchStage::ChannelsLoaded,
                    SearchStagePage {
                        items: stage_a_merged.items,
                        next_start: movie_page.next_start,
                        has_more: movie_page.has_more,
                        totals,
                        supplemental_total,
                        error: stage_a_error,
                    },
                ),
            );
        }
        Err(_) => {
            publish_search_page(
                &publish_deps,
                search_page_payload(
                    SearchStage::ChannelsFailed,
                    SearchStagePage {
                        items: stage_a_merged.items,
                        next_start: movie_page.next_start,
                        has_more: movie_page.has_more,
                        totals,
                        supplemental_total,
                        error: stage_a_error,
                    },
                ),
            );
        }
    }
}

/// Only a definitive refresh rejection asks the user to sign in again.
pub(super) struct StageAFailure {
    pub(super) message: String,
    pub(super) session_expired: bool,
}

pub(super) fn stage_a_failure(refresh_rejected: bool) -> StageAFailure {
    if refresh_rejected {
        StageAFailure {
            message: "Your Adult Hub session expired. Sign in again and retry.".into(),
            session_expired: true,
        }
    } else {
        StageAFailure {
            message: "Could not reach Adult Hub. Check the connection and retry.".into(),
            session_expired: false,
        }
    }
}

/// Which of the two search stages produced a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SearchStage {
    /// Catalog and taxonomy sources; the channel request is still running.
    First,
    /// The channel request answered and its rows were merged.
    ChannelsLoaded,
    /// The channel request failed after stage A was published.
    ChannelsFailed,
}

/// The merged page one stage publishes.
pub(super) struct SearchStagePage {
    pub(super) items: Vec<TvItem>,
    pub(super) next_start: usize,
    pub(super) has_more: bool,
    pub(super) totals: SearchTypeTotals,
    pub(super) supplemental_total: usize,
    /// Stage A's error, carried into the channel stage so it stays on screen.
    pub(super) error: String,
}

/// Builds what one search stage sends to the UI: stage A advertises the channel
/// spinner, the channel stage keeps the scroll position and reports its own
/// failure without dropping the stage A message.
pub(super) fn search_page_payload(
    stage: SearchStage,
    page: SearchStagePage,
) -> SearchPublishPayload {
    let SearchStagePage {
        items,
        next_start,
        has_more,
        totals,
        supplemental_total,
        error,
    } = page;
    let mut payload = SearchPublishPayload {
        items,
        next_start,
        totals,
        has_more,
        supplemental_total,
        search_error_message: error,
        ..Default::default()
    };
    match stage {
        SearchStage::First => payload.channels_loading = true,
        SearchStage::ChannelsLoaded => payload.preserve_scroll = true,
        SearchStage::ChannelsFailed => {
            payload.preserve_scroll = true;
            payload.channel_error = "Failed to load channel videos".into();
        }
    }
    payload
}

/// The payload for a search that stopped before any stage ran.
pub(super) fn search_payload_error(message: impl Into<String>) -> SearchPublishPayload {
    SearchPublishPayload {
        search_error_message: message.into(),
        ..Default::default()
    }
}

/// The totals the header shows: the server total while it is larger, otherwise
/// the rows actually on screen, so a count never contradicts the grid.
pub(super) fn search_totals(
    totals: SearchTypeTotals,
    counts: (usize, usize, usize, usize, usize),
) -> SearchTypeTotals {
    let (movie, performer, studio, tag, channel) = counts;
    SearchTypeTotals {
        movie: totals.movie.max(movie),
        performer: totals.performer.max(performer),
        studio: totals.studio.max(studio),
        tag: totals.tag.max(tag),
        channel: totals.channel.max(channel),
    }
}

/// Every match one search page reports, the number under the "All" tab.
pub(super) fn search_total_count(totals: &SearchTypeTotals) -> usize {
    totals.movie + totals.performer + totals.studio + totals.tag + totals.channel
}

/// The tab a search row belongs to. The Android client separates library items,
/// performers and channel videos, so the desktop search marks every row with
/// the source that produced it and narrows by that mark.
pub(super) fn search_item_matches_kind(item: &TvItem, kind: &str) -> bool {
    match kind {
        "movies" => {
            !item.is_telegram()
                && !item.genres.iter().any(|tag| {
                    tag == "__adult_hub_performer"
                        || tag == "__adult_hub_studio"
                        || tag == "__adult_hub_genre"
                        || tag == "__adult_hub_channel_search"
                })
        }
        "performers" => item.genres.iter().any(|tag| tag == "__adult_hub_performer"),
        "studios" => item.genres.iter().any(|tag| tag == "__adult_hub_studio"),
        "tags" => item.genres.iter().any(|tag| tag == "__adult_hub_genre"),
        "channels" => {
            item.is_telegram()
                || item
                    .genres
                    .iter()
                    .any(|tag| tag == "__adult_hub_channel_search")
        }
        _ => true,
    }
}

/// The sectioned "All" view is a capped preview, so only the flat Movies tab
/// pages.
pub(super) fn search_kind_pages(kind: &str, all_has_more: bool) -> bool {
    kind == "movies" && all_has_more
}

/// One search page on its way to the UI, plus the state that goes with it.
#[derive(Default)]
pub(super) struct SearchPublishPayload {
    items: Vec<TvItem>,
    next_start: usize,
    totals: SearchTypeTotals,
    has_more: bool,
    supplemental_total: usize,
    search_error_message: String,
    is_unauth: bool,
    channels_loading: bool,
    channel_error: String,
    preserve_scroll: bool,
}

/// The handles a published search page needs; cloned into the UI callback.
struct SearchPublishDeps {
    weak: slint::Weak<MainWindow>,
    query: String,
    local_store: Arc<LocalStore>,
    filters: CatalogFilters,
    catalog_paging: Arc<Mutex<CatalogPageState>>,
    cached_catalog: Arc<Mutex<Vec<TvItem>>>,
    catalog_generation: Arc<AtomicU64>,
    recent_queries: Vec<String>,
    image_server: Option<String>,
    token_for_refresh: Option<String>,
    request_id: u64,
}

/// Renders one search page on the UI thread: cards, counts and the follow-up
/// thumbnail refresh.
fn publish_search_page(deps: &SearchPublishDeps, payload: SearchPublishPayload) {
    let SearchPublishPayload {
        items,
        next_start,
        totals,
        has_more,
        supplemental_total,
        search_error_message,
        is_unauth,
        channels_loading,
        channel_error,
        preserve_scroll,
    } = payload;
    let local_store = deps.local_store.clone();
    let filtered = filter_catalog_items(items, &local_store);
    let (movie_count, performer_count, studio_count, tag_count, channel_count) =
        search_result_counts(&filtered);
    let totals = search_totals(
        totals,
        (
            movie_count,
            performer_count,
            studio_count,
            tag_count,
            channel_count,
        ),
    );
    let aggregate = search_total_count(&totals);
    let weak = deps.weak.clone();
    let query = deps.query.clone();
    let local_store = deps.local_store.clone();
    let filters = deps.filters.clone();
    let catalog_paging = deps.catalog_paging.clone();
    let cached_catalog = deps.cached_catalog.clone();
    let catalog_generation = deps.catalog_generation.clone();
    let recent_queries = deps.recent_queries.clone();
    let image_server = deps.image_server.clone();
    let token_for_refresh = deps.token_for_refresh.clone();
    let request_id = deps.request_id;
    let _ = slint::invoke_from_event_loop(move || {
        let Some(ui) = weak.upgrade() else { return };
        if !catalog_generation_is_current(&catalog_generation, request_id) {
            return;
        }
        *catalog_paging
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = CatalogPageState {
            category: "Latest".into(),
            is_search: !query.is_empty(),
            query,
            drilldown: false,
            library_id: local_store
                .get_setting("selected_library_id")
                .ok()
                .flatten()
                .unwrap_or_default(),
            next_start,
            has_more,
            loading_more: false,
            filters,
            supplemental_total,
            // A search result list is never a shuffle sequence.
            random_seed: None,
        };
        *cached_catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = filtered.clone();
        let cards = filtered
            .iter()
            .map(|item| {
                image_server.as_ref().map_or_else(
                    || tv_item_to_card(item),
                    |server| tv_item_to_card_for_server(item, server),
                )
            })
            .collect::<Vec<_>>();
        if preserve_scroll {
            crate::catalog::set_catalog_preserving_scroll(&ui, cards.clone());
        } else {
            set_catalog(&ui, cards.clone());
        }
        if ui.get_search_results_filter() == "all" {
            set_search_sections(&ui, &cards);
        }
        set_recent_searches(&ui, recent_queries);
        ui.set_search_movie_count(movie_count as i32);
        ui.set_search_performer_count(performer_count as i32);
        ui.set_search_studio_count(studio_count as i32);
        ui.set_search_tag_count(tag_count as i32);
        ui.set_search_channel_count(channel_count as i32);
        ui.set_search_movie_total(totals.movie as i32);
        ui.set_search_performer_total(totals.performer as i32);
        ui.set_search_studio_total(totals.studio as i32);
        ui.set_search_tag_total(totals.tag as i32);
        ui.set_search_channel_total(totals.channel as i32);
        ui.set_search_error_message(search_error_message.into());
        ui.set_search_channels_loading(channels_loading);
        ui.set_search_channel_error(channel_error.into());
        ui.set_search_all_has_more(has_more);
        ui.set_search_all_total_count(aggregate as i32);
        ui.set_catalog_has_more(has_more);
        ui.set_catalog_total_count(aggregate as i32);
        ui.set_catalog_count_is_filtered(false);
        ui.set_is_loading_more(false);
        ui.set_is_loading_catalog(false);
        ui.set_status("Ready".into());
        ui.set_status_color(slint::Color::from_rgb_u8(140, 200, 160));
        if let Some(token) = token_for_refresh {
            let model = ui.get_catalog_items();
            let cards = (0..model.row_count())
                .filter_map(|index| model.row_data(index))
                .collect::<Vec<_>>();
            refresh_catalog_thumbnails_async(
                ui.as_weak(),
                cards,
                token,
                cached_catalog.clone(),
                Some((catalog_generation.clone(), request_id)),
            );
        }
        if is_unauth {
            crate::playback::show_session_expired_prompt(&ui);
        }
    });
}

/// The Android search screen separates library items, performers, and Resolver
/// channel videos. Keep the combined desktop search and let the user narrow it
/// locally without issuing duplicate network requests.
pub(super) fn install_search_result_filter_handler(
    ui: &MainWindow,
    ctx: &AppContext,
    state: &BrowsingHandlerState,
) {
    let cached_catalog = ctx.catalog.cached_catalog.clone();
    let catalog_generation = state.catalog_generation.clone();
    let catalog_paging = state.catalog_paging.clone();
    let credential_store = ctx.credential_store.clone();

    {
        let weak = ui.as_weak();
        let cached_catalog = cached_catalog.clone();
        let catalog_generation = catalog_generation.clone();
        let catalog_paging = catalog_paging.clone();
        let credential_store = credential_store.clone();
        ui.on_filter_search_results(move |kind| {
            let Some(ui) = weak.upgrade() else { return };
            if !ui.get_is_catalog_search_results() {
                return;
            }

            let items = cached_catalog
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let filtered = items
                .into_iter()
                .filter(|item| search_item_matches_kind(item, kind.as_str()))
                .collect::<Vec<_>>();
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

            let request_id = catalog_generation.fetch_add(1, Ordering::SeqCst) + 1;
            let mut paging = catalog_paging
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            paging.loading_more = false;
            // The sectioned "All" view is a capped preview, so it never pages;
            // the flat Movies tab owns pagination and filters each mixed page
            // down to movies on append.
            paging.has_more = search_kind_pages(kind.as_str(), ui.get_search_all_has_more());
            let has_more = paging.has_more;
            drop(paging);

            ui.set_search_results_filter(kind.clone());
            let per_type_total = match kind.as_str() {
                "movies" => ui.get_search_movie_total(),
                "performers" => ui.get_search_performer_total(),
                "studios" => ui.get_search_studio_total(),
                "tags" => ui.get_search_tag_total(),
                "channels" => ui.get_search_channel_total(),
                _ => ui.get_search_all_total_count(),
            };
            ui.set_catalog_total_count(per_type_total.max(filtered.len() as i32));
            ui.set_catalog_count_is_filtered(false);
            ui.set_is_loading_more(false);
            ui.set_focused_card_index(-1);
            set_catalog(&ui, cards.clone());
            // set_catalog resets paging flags, so the page state must land
            // after it or the typed tab loses its load-more trigger.
            ui.set_catalog_has_more(has_more);
            // Only All renders sections. A typed tab holds one type, so
            // rebuilding here would blank the other four models for nothing;
            // switching back to All rebuilds them from the full list.
            if kind == "all" {
                set_search_sections(&ui, &cards);
            }

            if let Some(session) = session {
                let filtered_items = Arc::new(Mutex::new(filtered));
                refresh_catalog_thumbnails_async(
                    weak.clone(),
                    cards,
                    session.access_token,
                    filtered_items,
                    Some((catalog_generation.clone(), request_id)),
                );
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stage_page(items: Vec<TvItem>, error: &str) -> SearchStagePage {
        SearchStagePage {
            items,
            next_start: 20,
            has_more: true,
            totals: SearchTypeTotals::default(),
            supplemental_total: 3,
            error: error.into(),
        }
    }

    fn tagged(id: &str, tags: &[&str]) -> TvItem {
        let mut item = TvItem::new(id, id);
        item.genres = tags.iter().map(|tag| (*tag).to_string()).collect();
        item
    }

    #[test]
    fn the_first_search_stage_keeps_the_channel_spinner_running() {
        let payload = search_page_payload(
            SearchStage::First,
            stage_page(vec![TvItem::new("a", "A")], ""),
        );
        assert!(payload.channels_loading);
        assert!(!payload.preserve_scroll);
        assert!(payload.channel_error.is_empty());
        assert_eq!(payload.items.len(), 1);
        assert_eq!(payload.next_start, 20);
        assert!(payload.has_more);
        assert_eq!(payload.supplemental_total, 3);
    }

    #[test]
    fn the_channel_stage_preserves_the_scroll_position() {
        let payload = search_page_payload(SearchStage::ChannelsLoaded, stage_page(Vec::new(), ""));
        assert!(payload.preserve_scroll);
        assert!(!payload.channels_loading);
        assert!(payload.channel_error.is_empty());
    }

    #[test]
    fn a_failed_channel_stage_reports_the_channel_error() {
        let payload = search_page_payload(SearchStage::ChannelsFailed, stage_page(Vec::new(), ""));
        assert!(payload.preserve_scroll);
        assert!(!payload.channels_loading);
        assert_eq!(payload.channel_error, "Failed to load channel videos");
    }

    #[test]
    fn a_failed_first_page_still_carries_the_stage_a_message() {
        // K3 from the code audit: a non-401 stage A failure used to lose its
        // message once the channel stage published the page.
        let message = "Could not reach Adult Hub. Check the connection and retry.";
        for stage in [
            SearchStage::First,
            SearchStage::ChannelsLoaded,
            SearchStage::ChannelsFailed,
        ] {
            let payload = search_page_payload(stage, stage_page(Vec::new(), message));
            assert_eq!(payload.search_error_message, message, "{stage:?}");
        }
    }

    #[test]
    fn stage_a_failure_marks_only_a_refresh_rejection_as_an_expired_session() {
        let expired = stage_a_failure(true);
        assert!(expired.session_expired);
        assert!(expired.message.contains("session expired"));

        let offline = stage_a_failure(false);
        assert!(!offline.session_expired);
        assert!(offline.message.starts_with("Could not reach Adult Hub"));
    }

    #[test]
    fn an_aborted_search_reports_only_its_message() {
        let payload = search_payload_error("Session expired. Sign in again and retry.");
        assert_eq!(
            payload.search_error_message,
            "Session expired. Sign in again and retry."
        );
        assert!(payload.items.is_empty());
        assert!(!payload.has_more);
        assert!(!payload.channels_loading);
        assert!(payload.channel_error.is_empty());
        assert_eq!(payload.next_start, 0);
    }

    #[test]
    fn search_totals_never_report_less_than_the_loaded_rows() {
        let server = SearchTypeTotals {
            movie: 500,
            performer: 0,
            studio: 3,
            tag: 0,
            channel: 0,
        };
        let merged = search_totals(server, (600, 4, 1, 2, 5));
        // The larger number wins, so a count never contradicts the grid.
        assert_eq!(merged.movie, 600);
        assert_eq!(merged.performer, 4);
        assert_eq!(merged.studio, 3);
        assert_eq!(merged.tag, 2);
        assert_eq!(merged.channel, 5);
    }

    #[test]
    fn search_total_count_sums_every_type() {
        let totals = SearchTypeTotals {
            movie: 1,
            performer: 2,
            studio: 3,
            tag: 4,
            channel: 5,
        };
        assert_eq!(search_total_count(&totals), 15);
        assert_eq!(search_total_count(&SearchTypeTotals::default()), 0);
    }

    #[test]
    fn search_kind_matches_only_its_own_rows() {
        let movie = TvItem::new("movie", "Movie");
        let performer = tagged("p", &["__adult_hub_performer"]);
        let studio = tagged("s", &["__adult_hub_studio"]);
        let genre = tagged("t", &["__adult_hub_genre"]);
        let channel_marker = tagged("c", &["__adult_hub_channel_search"]);
        let telegram = TvItem::new("telegram:room:1:2", "Telegram row");

        assert!(search_item_matches_kind(&movie, "movies"));
        assert!(!search_item_matches_kind(&performer, "movies"));
        assert!(!search_item_matches_kind(&telegram, "movies"));
        assert!(search_item_matches_kind(&performer, "performers"));
        assert!(!search_item_matches_kind(&studio, "performers"));
        assert!(search_item_matches_kind(&studio, "studios"));
        assert!(search_item_matches_kind(&genre, "tags"));
        assert!(!search_item_matches_kind(&movie, "tags"));
        assert!(search_item_matches_kind(&channel_marker, "channels"));
        assert!(search_item_matches_kind(&telegram, "channels"));
        // The sectioned view keeps every row.
        assert!(search_item_matches_kind(&performer, "all"));
        assert!(search_item_matches_kind(&telegram, "all"));
    }

    #[test]
    fn only_the_movies_tab_pages() {
        assert!(search_kind_pages("movies", true));
        assert!(!search_kind_pages("movies", false));
        for kind in ["all", "performers", "studios", "tags", "channels"] {
            assert!(!search_kind_pages(kind, true), "{kind} must not page");
        }
    }
}
