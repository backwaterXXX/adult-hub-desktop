use super::home_categories::{
    cached_home_categories, catalog_lookup_id, clear_home_categories_cache,
    has_unresolved_raw_title, resume_title_needs_hydration,
};
use crate::catalog::{
    append_catalog_page, filter_catalog_items, refresh_catalog_thumbnails_async,
    sample_catalog_tv_items, set_catalog, tv_item_to_card, tv_item_to_card_for_server,
};
use crate::context::AppContext;
use crate::{HomeCategoryOption, HomeCategoryShelfData, MainWindow, VideoCardData};
use adult_hub_client::{
    AdultHubClient, CatalogTaxonomyQuery, CatalogVideosQuery, ServiceUrlPolicy,
    ServiceUrlValidation, TvItem, TvItemsPage,
};
use adult_hub_storage::{LocalStore, Session};
use slint::{ComponentHandle, Model};
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

mod auth;
mod catalog_browse;
mod fetch;
mod filters;
mod home;
mod home_refresh;
mod navigation;
mod random;
mod search;

use auth::install_auth_handlers;
use catalog_browse::install_catalog_browse_handlers;
use filters::*;
pub use home::restore_saved_home_data;
use home::{resolve_home_category_ids, set_home_category_options, set_home_shelves};
use home_refresh::install_home_refresh_handler;
pub use navigation::current_nav_destination;
use navigation::install_screen_navigation_handlers;
use random::random_catalog_page;
use search::{install_search_handlers, install_search_result_filter_handler};

// Re-exported for `tests`, which reach these through `use super::*`.
#[cfg(test)]
pub(crate) use catalog_browse::{
    LoadMoreGate, catalog_total_for_page, category_loading_message, category_query,
    is_category_reclick_refresh, load_more_gate, merge_browse_page,
};

pub(super) const CATALOG_PAGE_SIZE: usize = 50;
const CHANNEL_SEARCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);
const CATALOG_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(60);
const SEARCH_DEBOUNCE_DELAY: std::time::Duration = std::time::Duration::from_millis(300);

#[derive(Debug)]
pub(super) enum CatalogError {
    Unauthorized,
    Api(String),
}

impl From<adult_hub_client::AdultHubError> for CatalogError {
    fn from(err: adult_hub_client::AdultHubError) -> Self {
        if err.is_unauthorized() {
            Self::Unauthorized
        } else {
            Self::Api(err.to_string())
        }
    }
}

impl CatalogError {
    fn is_unauthorized(&self) -> bool {
        matches!(self, Self::Unauthorized)
    }
}

impl std::fmt::Display for CatalogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unauthorized => write!(f, "Session expired"),
            Self::Api(message) => write!(f, "{message}"),
        }
    }
}

/// Every piece of catalog-search state that must change together when the user
/// leaves a search (the central "Clear search" action). The edited field text,
/// the applied query and the results state are tracked separately on purpose:
/// clearing one without the others desynchronizes the field, the counter and
/// the list. History (`search_history` rows) is deliberately not part of this
/// state — clearing the current query must not erase remembered searches.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CatalogSearchState {
    typed_query: String,
    applied_query: String,
    in_results: bool,
    error_message: String,
    all_has_more: bool,
    all_total_count: i32,
    results_filter: String,
}

impl CatalogSearchState {
    fn cleared() -> Self {
        Self {
            typed_query: String::new(),
            applied_query: String::new(),
            in_results: false,
            error_message: String::new(),
            all_has_more: false,
            all_total_count: 0,
            results_filter: "all".into(),
        }
    }

    fn apply(&self, ui: &MainWindow) {
        ui.set_search_query(self.typed_query.as_str().into());
        ui.set_search_applied_query(self.applied_query.as_str().into());
        ui.set_is_catalog_search_results(self.in_results);
        ui.set_search_error_message(self.error_message.as_str().into());
        ui.set_search_all_has_more(self.all_has_more);
        ui.set_search_all_total_count(self.all_total_count);
        ui.set_search_results_filter(self.results_filter.as_str().into());
    }
}

fn catalog_generation_is_current(generation: &AtomicU64, request_id: u64) -> bool {
    generation.load(Ordering::SeqCst) == request_id
}

fn search_context(screen: &str, category: &str, drilldown: bool) -> &'static str {
    if screen == "channels" {
        "channels"
    } else if drilldown {
        "category_drilldown"
    } else {
        match category {
            "Performers" => "performers",
            "Studios" => "studios",
            "Categories" => "tags",
            "Favorites" => "favorites",
            "Watch History" => "history",
            "Continue Watching" | "Resume" => "resume",
            _ => "movies",
        }
    }
}

fn resolved_search_context(screen: &str, category: &str, drilldown: bool, genre: &str) -> String {
    match search_context(screen, category, drilldown) {
        "category_drilldown" => format!("category:{genre}"),
        context => context.to_string(),
    }
}

pub(super) fn search_context_label(
    screen: &str,
    category: &str,
    drilldown: bool,
    genre: &str,
) -> String {
    if screen == "channels" {
        "channels".to_string()
    } else if drilldown {
        format!("category \"{genre}\"")
    } else {
        match category {
            "Performers" => "performers",
            "Studios" => "studios",
            "Categories" => "categories",
            "Favorites" => "favorites",
            "Watch History" => "watch history",
            "Continue Watching" | "Resume" => "continue watching",
            _ => "movies",
        }
        .to_string()
    }
}

pub fn active_search_context(ui: &MainWindow) -> String {
    resolved_search_context(
        ui.get_active_screen().as_str(),
        ui.get_active_category().as_str(),
        ui.get_catalog_category_drilldown(),
        ui.get_catalog_genre_query().as_str(),
    )
}

pub fn refresh_recent_searches_for_context(ui: &MainWindow, store: &LocalStore) {
    let ctx = active_search_context(ui);
    let items = store
        .get_search_history_context(&ctx, 8)
        .unwrap_or_default();
    set_recent_searches(ui, items);
}

fn set_recent_searches(ui: &MainWindow, searches: Vec<String>) {
    let items: Vec<slint::SharedString> = searches.into_iter().map(Into::into).collect();
    ui.set_recent_searches(Rc::new(slint::VecModel::from(items)).into());
}

fn search_result_counts(items: &[TvItem]) -> (usize, usize, usize, usize, usize) {
    let mut movies = 0;
    let mut performers = 0;
    let mut studios = 0;
    let mut tags = 0;
    let mut channels = 0;
    for item in items {
        if item.genres.iter().any(|tag| tag == "__adult_hub_performer") {
            performers += 1;
        } else if item.genres.iter().any(|tag| tag == "__adult_hub_studio") {
            studios += 1;
        } else if item.genres.iter().any(|tag| tag == "__adult_hub_genre") {
            tags += 1;
        } else if item.is_telegram()
            || item
                .genres
                .iter()
                .any(|tag| tag == "__adult_hub_channel_search")
        {
            channels += 1;
        } else {
            movies += 1;
        }
    }
    (movies, performers, studios, tags, channels)
}

fn set_search_sections(ui: &MainWindow, cards: &[VideoCardData]) {
    crate::catalog::set_search_sections(ui, cards.iter().cloned());
}

/// Whether a card belongs to the flat search tab `kind`. Untyped kinds ("all")
/// keep every card.
fn card_matches_search_filter(card: &VideoCardData, kind: &str) -> bool {
    crate::catalog::search_filter_bucket(kind)
        .is_none_or(|bucket| crate::catalog::search_section_bucket(&card.provider) == bucket)
}

#[derive(Clone, Default)]
struct CatalogPageState {
    category: String,
    query: String,
    drilldown: bool,
    /// True only for the global multi-source search results view. Scoped
    /// searches keep a query but continue through the category paging path.
    is_search: bool,
    library_id: String,
    next_start: usize,
    has_more: bool,
    loading_more: bool,
    filters: CatalogFilters,
    supplemental_total: usize,
}

/// Server-reported match totals per result type for a search. Zero means
/// "unknown" and falls back to the loaded count at publish time. Channels
/// are returned in full by the Resolver, so their loaded count is the total.
#[derive(Clone, Copy, Default)]
struct SearchTypeTotals {
    movie: usize,
    performer: usize,
    studio: usize,
    tag: usize,
    channel: usize,
}

#[derive(Clone)]
struct CatalogViewSnapshot {
    cards: Vec<VideoCardData>,
    items: Vec<TvItem>,
    page: CatalogPageState,
    cached_at: std::time::Instant,
    total_count: i32,
    has_more: bool,
    scroll_y: f32,
    anchor_index: i32,
    anchor_screen_y: f32,
    more_error: String,
    is_search: bool,
    search_query: String,
    search_applied_query: String,
    search_error: String,
    search_results_filter: String,
    search_movie_count: i32,
    search_performer_count: i32,
    search_studio_count: i32,
    search_tag_count: i32,
    search_channel_count: i32,
    search_movie_total: i32,
    search_performer_total: i32,
    search_studio_total: i32,
    search_tag_total: i32,
    search_channel_total: i32,
    search_all_has_more: bool,
    search_all_total_count: i32,
}

fn catalog_view_key(page: &CatalogPageState) -> String {
    format!(
        "{}\0{}\0{}\0{}\0{}\0{:?}",
        page.library_id, page.category, page.query, page.drilldown, page.is_search, page.filters
    )
}

/// Drop the remembered field text from every stored view of `category` after
/// an explicit "Clear search" so the old query does not reappear on restore.
fn clear_saved_view_queries(
    views: &Rc<RefCell<std::collections::HashMap<String, CatalogViewSnapshot>>>,
    category: &str,
) {
    for snapshot in views.borrow_mut().values_mut() {
        if snapshot.page.category == category {
            snapshot.search_query.clear();
        }
    }
}

/// Scoped query pages are cached under their category, query, filters, and
/// drilldown state. Transition callers decide whether the current view should
/// be saved; Clear search opts out so the old results are not filed under an
/// empty-query key.
fn save_catalog_view(
    ui: &MainWindow,
    paging: &Arc<Mutex<CatalogPageState>>,
    cached_items: &Arc<Mutex<Vec<TvItem>>>,
    views: &Rc<RefCell<std::collections::HashMap<String, CatalogViewSnapshot>>>,
) {
    if ui.get_is_loading_catalog() {
        return;
    }
    let mut page = paging
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if page.category.is_empty() {
        return;
    }
    page.loading_more = false;
    let model = ui.get_catalog_items();
    let cards = (0..model.row_count())
        .filter_map(|index| model.row_data(index))
        .collect::<Vec<_>>();
    let snapshot = CatalogViewSnapshot {
        cards,
        items: cached_items
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone(),
        page: page.clone(),
        cached_at: std::time::Instant::now(),
        total_count: ui.get_catalog_total_count(),
        has_more: ui.get_catalog_has_more(),
        scroll_y: ui.get_catalog_scroll_y(),
        anchor_index: ui.get_catalog_anchor_index(),
        anchor_screen_y: ui.get_catalog_anchor_screen_y(),
        more_error: ui.get_catalog_more_error().to_string(),
        is_search: page.is_search,
        search_query: if !page.is_search && page.category != "Performers" && !page.query.is_empty()
        {
            page.query.clone()
        } else {
            ui.get_search_query().to_string()
        },
        search_applied_query: if !page.is_search && !page.query.is_empty() {
            page.query.clone()
        } else {
            ui.get_search_applied_query().to_string()
        },
        search_error: ui.get_search_error_message().to_string(),
        search_results_filter: ui.get_search_results_filter().to_string(),
        search_movie_count: ui.get_search_movie_count(),
        search_performer_count: ui.get_search_performer_count(),
        search_studio_count: ui.get_search_studio_count(),
        search_tag_count: ui.get_search_tag_count(),
        search_channel_count: ui.get_search_channel_count(),
        search_movie_total: ui.get_search_movie_total(),
        search_performer_total: ui.get_search_performer_total(),
        search_studio_total: ui.get_search_studio_total(),
        search_tag_total: ui.get_search_tag_total(),
        search_channel_total: ui.get_search_channel_total(),
        search_all_has_more: ui.get_search_all_has_more(),
        search_all_total_count: ui.get_search_all_total_count(),
    };
    views.borrow_mut().insert(catalog_view_key(&page), snapshot);
}

fn restore_catalog_view(
    ui: &MainWindow,
    key: &str,
    paging: &Arc<Mutex<CatalogPageState>>,
    cached_items: &Arc<Mutex<Vec<TvItem>>>,
    views: &Rc<RefCell<std::collections::HashMap<String, CatalogViewSnapshot>>>,
    generation: &Arc<AtomicU64>,
    search_generation: &Arc<AtomicU64>,
) -> Option<(u64, Vec<VideoCardData>)> {
    let snapshot = views.borrow().get(key).cloned()?;
    if !snapshot.is_search && snapshot.cached_at.elapsed() > CATALOG_CACHE_TTL {
        views.borrow_mut().remove(key);
        return None;
    }
    let request_id = generation.fetch_add(1, Ordering::SeqCst) + 1;
    search_generation.fetch_add(1, Ordering::SeqCst);
    let mut page = snapshot.page.clone();
    page.loading_more = false;
    sync_catalog_filters_to_ui(ui, &page.category, &page.filters);
    ui.set_catalog_category_drilldown(page.drilldown);
    if page.category == "Performers" {
        ui.set_performer_search_query(page.query.clone().into());
    }
    *paging
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = page;
    *cached_items
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = snapshot.items.clone();

    set_catalog(ui, snapshot.cards.clone());
    ui.set_catalog_total_count(snapshot.total_count);
    ui.set_catalog_has_more(snapshot.has_more);
    ui.set_catalog_more_error(snapshot.more_error.into());
    ui.set_is_loading_catalog(false);
    ui.set_is_loading_more(false);
    ui.set_is_catalog_search_results(snapshot.is_search);
    ui.set_search_query(snapshot.search_query.into());
    ui.set_search_applied_query(snapshot.search_applied_query.into());
    ui.set_search_error_message(snapshot.search_error.into());
    ui.set_search_results_filter(snapshot.search_results_filter.clone().into());
    ui.set_search_movie_count(snapshot.search_movie_count);
    ui.set_search_performer_count(snapshot.search_performer_count);
    ui.set_search_studio_count(snapshot.search_studio_count);
    ui.set_search_tag_count(snapshot.search_tag_count);
    ui.set_search_channel_count(snapshot.search_channel_count);
    ui.set_search_movie_total(snapshot.search_movie_total);
    ui.set_search_performer_total(snapshot.search_performer_total);
    ui.set_search_studio_total(snapshot.search_studio_total);
    ui.set_search_tag_total(snapshot.search_tag_total);
    ui.set_search_channel_total(snapshot.search_channel_total);
    ui.set_search_all_has_more(snapshot.search_all_has_more);
    ui.set_search_all_total_count(snapshot.search_all_total_count);
    ui.set_search_channels_loading(false);
    ui.set_search_channel_error("".into());
    // Sections belong to the mixed All view only. Typed-tab and catalogue
    // snapshots must not rebuild them; All repopulates from the full list.
    if snapshot.is_search && snapshot.search_results_filter == "all" {
        set_search_sections(ui, &snapshot.cards);
    }
    ui.set_catalog_anchor_index(snapshot.anchor_index);
    ui.set_catalog_anchor_screen_y(snapshot.anchor_screen_y);
    ui.set_catalog_anchor_pending(!snapshot.cards.is_empty());
    ui.set_catalog_scroll_y(snapshot.scroll_y);
    ui.set_status("Ready".into());
    ui.set_status_color(slint::Color::from_rgb_u8(140, 200, 160));
    Some((request_id, snapshot.cards))
}

/// Filters that actually drive the visible list. Search results are always
/// video lists, so they use the "Latest" filter set — the same set the badge
/// and the chips show. Outside search, each category owns its filters. Keeping
/// one scope for display and application is what makes query, filters, the
/// active-filter counter and the rendered results describe one state.
/// Continue Watching duplicated the local Watch History list, so saved or
/// restored navigation entries for it land on History instead of a dead view.
fn legacy_catalog_category(category: &str) -> &str {
    match category {
        "Continue Watching" | "Resume" => "Watch History",
        other => other,
    }
}

fn catalog_filter_scope(ui: &MainWindow) -> String {
    if ui.get_is_catalog_search_results() || ui.get_catalog_category_drilldown() {
        "Latest".to_string()
    } else {
        ui.get_active_category().to_string()
    }
}

/// Re-run whichever list the user is looking at, from page one. Search must
/// stay a search (refetching the *applied* query, not the field text) and a
/// plain browse must stay a category listing, so the rendered results always
/// match the query, filters and counter that are on screen.
fn refresh_active_catalog(ui: &MainWindow) {
    if ui.get_is_catalog_search_results() {
        let applied = ui.get_search_applied_query().to_string();
        if !applied.trim().is_empty() {
            ui.invoke_search_catalog(applied.into());
            return;
        }
    }
    ui.invoke_filter_category(ui.get_active_category());
}

fn filter_performer_results(
    items: &[TvItem],
    letter: &str,
    photo_only: bool,
    search_query: &str,
) -> Vec<TvItem> {
    let first_letter = letter
        .trim()
        .chars()
        .next()
        .map(|char| char.to_lowercase().to_string());
    let search_query = search_query.trim().to_lowercase();
    items
        .iter()
        .filter(|item| item.genres.iter().any(|tag| tag == "__adult_hub_performer"))
        .filter(|item| search_query.is_empty() || item.title.to_lowercase().contains(&search_query))
        .filter(|item| {
            first_letter.as_ref().is_none_or(|letter| {
                item.title
                    .chars()
                    .next()
                    .is_some_and(|first| first.to_lowercase().to_string() == *letter)
            })
        })
        .filter(|item| {
            !photo_only
                || item
                    .primary_image_tag
                    .as_ref()
                    .is_some_and(|tag| !tag.trim().is_empty())
        })
        .cloned()
        .collect()
}

pub(super) struct CatalogPage {
    pub(super) items: Vec<TvItem>,
    pub(super) next_start: usize,
    pub(super) total_count: usize,
    pub(super) has_more: bool,
    pub(super) supplemental_total: usize,
}

fn reported_catalog_total(
    is_search: bool,
    is_studios: bool,
    query: &str,
    has_more: bool,
    page_total: usize,
    cards_len: usize,
) -> i32 {
    let is_studio_search = is_studios && !query.trim().is_empty();
    if !is_search && is_studio_search {
        // Studio search totals count raw server rows before client-side
        // aggregation, and stay stable through the final page.
        page_total as i32
    } else if !is_search && (is_studios || !has_more) {
        cards_len as i32
    } else {
        page_total as i32
    }
}

/// Matches a catalog item against a lowercased, trimmed search query.
///
/// Titles, ids and overviews are matched by substring. A `telegram:` prefix is
/// ignored for id matching so a pasted Telegram reference still finds its item.
/// Older releases keyed some Telegram items by an opaque hash
/// (`telegram:<hash>`) instead of the canonical provider reference. Those rows
/// are still candidates for a title-based remap, but are never valid API ids.
fn is_legacy_telegram_hash_id(id: &str) -> bool {
    id.strip_prefix("telegram:")
        .is_some_and(|rest| !rest.contains(':'))
}

/// Playback id for one entry of the local resume ("Continue watching") shelf.
///
/// Telegram rows are keyed by the provider reference, but older builds stored the
/// catalog id (`telegram:<ref>`) inside the row, and rows written from a catalog
/// item nested the prefix again. Prefixing such a value unconditionally produced
/// `telegram:telegram:…` - an id the catalog and the resolver both reject - so the
/// card opened a 404. Hub rows keep their own catalog id instead of a fake prefix.
fn resume_item_id(video_id: &str) -> Option<String> {
    let raw = video_id.trim();
    if raw.is_empty() {
        return None;
    }
    if let Some(full_id) = crate::phash::canonical_telegram_id(raw) {
        return Some(full_id);
    }
    if raw.starts_with("telegram:") {
        // Legacy opaque hash rows are remapped by title further down the shelf.
        let bare = adult_hub_storage::normalize_telegram_provider_id(raw);
        return Some(format!("telegram:{bare}"));
    }
    Some(raw.to_string())
}

fn item_matches_query(item: &TvItem, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let stripped = query.strip_prefix("telegram:").unwrap_or(query).trim();
    item.title.to_lowercase().contains(query)
        || item.id.to_lowercase().contains(query)
        || item
            .provider_video_id
            .as_deref()
            .is_some_and(|provider_id| {
                let provider_id = provider_id.to_lowercase();
                provider_id.contains(query)
                    || (!stripped.is_empty() && provider_id.contains(stripped))
            })
        || item
            .overview
            .as_deref()
            .is_some_and(|overview| overview.to_lowercase().contains(query))
}

struct BrowsingHandlerState {
    catalog_generation: Arc<AtomicU64>,
    search_debounce_generation: Arc<AtomicU64>,
    performer_search_generation: Arc<AtomicU64>,
    catalog_paging: Arc<Mutex<CatalogPageState>>,
    catalog_views: Rc<RefCell<std::collections::HashMap<String, CatalogViewSnapshot>>>,
    catalog_filters: Arc<Mutex<std::collections::HashMap<String, CatalogFilters>>>,
    catalog_filter_options: Arc<Mutex<Vec<CatalogFilterChoice>>>,
}

impl BrowsingHandlerState {
    fn new(local_store: &LocalStore) -> Self {
        Self {
            catalog_generation: Arc::new(AtomicU64::new(0)),
            search_debounce_generation: Arc::new(AtomicU64::new(0)),
            performer_search_generation: Arc::new(AtomicU64::new(0)),
            catalog_paging: Arc::new(Mutex::new(CatalogPageState::default())),
            catalog_views: Rc::new(RefCell::new(std::collections::HashMap::new())),
            catalog_filters: Arc::new(Mutex::new(load_catalog_filters(local_store))),
            catalog_filter_options: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

pub fn install_stage2_handlers(ui: &MainWindow, ctx: &AppContext) {
    refresh_recent_searches_for_context(ui, &ctx.local_store);
    install_navigation_and_auth_handlers(ui, ctx);

    let state = BrowsingHandlerState::new(&ctx.local_store);
    install_home_handlers(ui, ctx, &state.catalog_views);
    install_catalog_filter_handlers(ui, ctx, &state);
    install_search_handlers(ui, ctx, &state);
    install_search_result_filter_handler(ui, ctx, &state);
    install_catalog_browse_handlers(ui, ctx, &state);
}

fn install_catalog_filter_handlers(
    ui: &MainWindow,
    ctx: &AppContext,
    state: &BrowsingHandlerState,
) {
    install_catalog_filter_toggle_handlers(ui, state);
    install_catalog_filter_picker_handlers(ui, ctx, state);
    install_surprise_me_handler(ui, ctx, state);
    install_catalog_text_filter_handlers(ui, state);
}

/// Sort, direction, unwatched/favorites and quality toggles.
fn install_catalog_filter_toggle_handlers(ui: &MainWindow, state: &BrowsingHandlerState) {
    let catalog_filters = state.catalog_filters.clone();

    {
        let weak = ui.as_weak();
        let filters = catalog_filters.clone();
        ui.on_update_catalog_filter(move |action| {
            let Some(ui) = weak.upgrade() else { return };
            let cat = catalog_filter_scope(&ui);
            let mut value = get_category_filters(&filters, &cat);
            match action.as_str() {
                "sort" => {
                    let (next, descending) = next_catalog_sort(value.sort);
                    value.sort = next;
                    value.descending = descending;
                }
                "direction" => {
                    value.descending = !value.descending;
                }
                "unwatched" => value.unwatched = !value.unwatched,
                "favorites" => value.favorites_only = !value.favorites_only,
                "quality-low" => value.quality = value.quality.toggled(QualityTier::Low),
                "quality-medium" => value.quality = value.quality.toggled(QualityTier::Medium),
                "quality-high" => value.quality = value.quality.toggled(QualityTier::High),
                "quality-clear" => value.quality = QualityTier::All,
                "performer-sort-az" => value.performer_sort = PerformerSort::NameAsc,
                "performer-sort-za" => value.performer_sort = PerformerSort::NameDesc,
                "performer-sort-videos" => value.performer_sort = PerformerSort::VideoCount,
                "duration" => value.duration = (value.duration + 1) % 4,
                _ => return,
            }
            set_category_filters(&filters, &cat, value.clone());
            sync_catalog_filters_to_ui(&ui, &cat, &value);
            // Any filter change restarts the list from page one; keeping a
            // mid-pagination cursor would mix two different result sets.
            refresh_active_catalog(&ui);
        });
    }
}

/// The filter sheet lists every choice once, then narrows the visible rows.
fn install_catalog_filter_picker_handlers(
    ui: &MainWindow,
    ctx: &AppContext,
    state: &BrowsingHandlerState,
) {
    let credential_store = ctx.credential_store.clone();
    let catalog_filters = state.catalog_filters.clone();
    let catalog_filter_options = state.catalog_filter_options.clone();

    {
        let weak = ui.as_weak();
        let credential_store = credential_store.clone();
        let catalog_filters = catalog_filters.clone();
        let catalog_filter_options = catalog_filter_options.clone();
        ui.on_open_catalog_filter_picker(move |kind| {
            let Some(ui) = weak.upgrade() else { return };
            let kind = kind.to_string();
            let Some(session) = credential_store.get().ok().flatten() else {
                catalog_filter_options
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clear();
                ui.set_catalog_filter_options_loading(false);
                ui.set_catalog_filter_options_message("Sign in to load filter choices".into());
                ui.set_catalog_filter_options(
                    Rc::new(slint::VecModel::from(Vec::<HomeCategoryOption>::new())).into(),
                );
                return;
            };
            if !matches!(kind.as_str(), "genre" | "studio" | "performer") {
                return;
            }

            let cat = ui.get_active_category().to_string();
            let filters = get_category_filters(&catalog_filters, &cat);
            let selected = match kind.as_str() {
                "genre" => filters.genre.clone(),
                "studio" => filters.studio.clone(),
                _ => filters.performer.clone(),
            };
            ui.set_catalog_filter_options_loading(true);
            ui.set_catalog_filter_options_message("".into());
            catalog_filter_options
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
            ui.set_catalog_filter_options(
                Rc::new(slint::VecModel::from(Vec::<HomeCategoryOption>::new())).into(),
            );

            let weak = weak.clone();
            let catalog_filter_options = catalog_filter_options.clone();
            let kind_for_worker = kind.clone();
            std::thread::spawn(move || {
                let result = match AdultHubClient::new(&session.server_url) {
                    Ok(client) => {
                        let client = client.with_token(&session.access_token);
                        let taxonomy_query = CatalogTaxonomyQuery {
                            offset: Some(0),
                            limit: Some(500),
                            q: None,
                        };
                        match kind_for_worker.as_str() {
                            "genre" => client.get_categories(&taxonomy_query).map(|response| {
                                response
                                    .items
                                    .into_iter()
                                    .map(|item| item.to_category_tv_item())
                                    .collect::<Vec<_>>()
                            }),
                            "studio" => client.get_studios(&taxonomy_query).map(|response| {
                                response
                                    .items
                                    .into_iter()
                                    .map(|item| item.to_studio_tv_item())
                                    .collect::<Vec<_>>()
                            }),
                            _ => client
                                .get_performers(&adult_hub_client::CatalogPerformersQuery {
                                    offset: Some(0),
                                    limit: Some(500),
                                    q: None,
                                    letter: None,
                                    photo_only: None,
                                    sort: Some("name"),
                                    direction: None,
                                })
                                .map(|response| {
                                    response
                                        .items
                                        .into_iter()
                                        .map(TvItem::from)
                                        .collect::<Vec<_>>()
                                }),
                        }
                        .map_err(|error| error.to_string())
                    }
                    Err(error) => Err(error.to_string()),
                };
                let (options, error) = match result {
                    Ok(items) => {
                        let mut seen = std::collections::HashSet::new();
                        let options = items
                            .into_iter()
                            .filter(|item| !item.title.trim().is_empty())
                            .filter(|item| seen.insert(item.title.to_lowercase()))
                            .map(|item| CatalogFilterChoice {
                                id: item.id,
                                name: item.title.clone(),
                                selected: item.title.eq_ignore_ascii_case(&selected),
                            })
                            .collect::<Vec<_>>();
                        (options, String::new())
                    }
                    Err(error) => (
                        Vec::new(),
                        format!("Couldn't load choices from Adult Hub: {error}"),
                    ),
                };
                slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        if ui.get_catalog_filter_picker_kind().as_str() != kind {
                            return;
                        }
                        *catalog_filter_options
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = options.clone();
                        ui.set_catalog_filter_options_loading(false);
                        let query = ui.get_catalog_filter_options_query().to_lowercase();
                        let visible_options = options
                            .iter()
                            .filter(|option| {
                                query.is_empty() || option.name.to_lowercase().contains(&query)
                            })
                            .cloned()
                            .collect::<Vec<_>>();
                        let message = if !error.is_empty() {
                            error
                        } else if options.is_empty() {
                            "No options are available".to_string()
                        } else if visible_options.is_empty() {
                            "No matching choices".to_string()
                        } else {
                            String::new()
                        };
                        ui.set_catalog_filter_options_message(message.into());
                        let ui_options = visible_options
                            .into_iter()
                            .map(|option| HomeCategoryOption {
                                id: option.id.into(),
                                name: option.name.into(),
                                selected: option.selected,
                            })
                            .collect::<Vec<_>>();
                        ui.set_catalog_filter_options(
                            Rc::new(slint::VecModel::from(ui_options)).into(),
                        );
                    }
                })
                .ok();
            });
        });
    }
    {
        let weak = ui.as_weak();
        let catalog_filter_options = catalog_filter_options.clone();
        ui.on_filter_catalog_filter_options(move |query| {
            let Some(ui) = weak.upgrade() else { return };
            let query = query.trim().to_lowercase();
            let options = catalog_filter_options
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let option_count = options.len();
            let match_count = options
                .iter()
                .filter(|option| query.is_empty() || option.name.to_lowercase().contains(&query))
                .count();
            let ui_options = options
                .into_iter()
                .filter(|option| query.is_empty() || option.name.to_lowercase().contains(&query))
                .map(|option| HomeCategoryOption {
                    id: option.id.into(),
                    name: option.name.into(),
                    selected: option.selected,
                })
                .collect::<Vec<_>>();
            ui.set_catalog_filter_options(Rc::new(slint::VecModel::from(ui_options)).into());
            ui.set_catalog_filter_options_message(if option_count == 0 {
                "No options are available".into()
            } else if match_count == 0 {
                "No matching choices".into()
            } else {
                "".into()
            });
        });
    }
}

/// Draws a random title from the active catalog.
fn install_surprise_me_handler(ui: &MainWindow, ctx: &AppContext, state: &BrowsingHandlerState) {
    let credential_store = ctx.credential_store.clone();
    let local_store = ctx.local_store.clone();
    let cached_catalog = ctx.catalog.cached_catalog.clone();
    let catalog_generation = state.catalog_generation.clone();
    let catalog_filters = state.catalog_filters.clone();

    {
        let weak = ui.as_weak();
        let credential_store = credential_store.clone();
        let local_store = local_store.clone();
        let cached_catalog = cached_catalog.clone();
        let catalog_generation = catalog_generation.clone();
        let catalog_filters = catalog_filters.clone();
        ui.on_surprise_me(move || {
            let Some(ui) = weak.upgrade() else { return };
            let category = ui.get_active_category().to_string();
            if category != "Latest" && category != "Favorites" {
                return;
            }
            let Some(session) = credential_store.get().ok().flatten() else {
                ui.set_status("Sign in to pick a random catalog title".into());
                return;
            };

            let filters = get_category_filters(&catalog_filters, &category);
            let request_id = catalog_generation.load(Ordering::SeqCst);
            ui.set_catalog_surprise_loading(true);
            ui.set_status("Finding a random title…".into());

            let weak = weak.clone();
            let local_store = local_store.clone();
            let cached_catalog = cached_catalog.clone();
            let catalog_generation = catalog_generation.clone();
            let category = category.clone();
            let requested_category = category.clone();
            std::thread::spawn(move || {
                let result = AdultHubClient::new(&session.server_url)
                    .map(|client| client.with_token(&session.access_token))
                    .and_then(|client| {
                        client.get_videos(&CatalogVideosQuery {
                            offset: Some(0),
                            limit: Some(50),
                            sort: Some("latest"),
                            is_favorite: (category == "Favorites" || filters.favorites_only)
                                .then_some(true),
                            category: (!filters.genre.is_empty()).then_some(filters.genre.as_str()),
                            studio: (!filters.studio.is_empty()).then_some(filters.studio.as_str()),
                            performer: (!filters.performer.is_empty())
                                .then_some(filters.performer.as_str()),
                            quality: filters.quality.query(),
                            ..Default::default()
                        })
                    });
                let network_error = result.as_ref().err().map(ToString::to_string);
                let mut candidates = result
                    .ok()
                    .map(|response| {
                        response
                            .items
                            .into_iter()
                            .map(TvItem::from)
                            .collect::<Vec<_>>()
                    })
                    .map(|items| filter_catalog_items(items, &local_store))
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|item| {
                        (category != "Favorites" || item.is_favorite) && filters.accepts(item)
                    })
                    .collect::<Vec<_>>();
                let target = if candidates.is_empty() {
                    None
                } else {
                    let index = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos() as usize
                        % candidates.len();
                    Some(candidates.swap_remove(index))
                }
                .or_else(|| {
                    let mut fallback = filter_catalog_items(
                        cached_catalog
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .clone(),
                        &local_store,
                    )
                    .into_iter()
                    .filter(|item| {
                        !item.genres.iter().any(|tag| {
                            tag == "__adult_hub_performer" || tag == "__adult_hub_channel_search"
                        }) && (category != "Favorites" || item.is_favorite)
                            && filters.accepts(item)
                    })
                    .collect::<Vec<_>>();
                    if fallback.is_empty() {
                        None
                    } else {
                        let index = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_nanos() as usize
                            % fallback.len();
                        Some(fallback.swap_remove(index))
                    }
                });

                slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    ui.set_catalog_surprise_loading(false);
                    if !catalog_generation_is_current(&catalog_generation, request_id)
                        || ui.get_active_screen().as_str() != "browse"
                        || ui.get_active_category().as_str() != requested_category.as_str()
                    {
                        return;
                    }
                    if let Some(item) = target {
                        ui.set_status(format!("Random pick: {}", item.title).into());
                        ui.invoke_open_item_detail(item.id.into());
                    } else if let Some(error) = network_error {
                        ui.set_status(format!("Could not find a random title: {error}").into());
                    } else {
                        ui.set_status("No titles match the current filters".into());
                    }
                })
                .ok();
            });
        });
    }
}

/// Genre, studio and performer text filters, shared by every catalog tab.
fn install_catalog_text_filter_handlers(ui: &MainWindow, state: &BrowsingHandlerState) {
    let catalog_filters = state.catalog_filters.clone();

    {
        let weak = ui.as_weak();
        let filters = catalog_filters.clone();
        ui.on_reset_catalog_text_filters(move || {
            if let Some(ui) = weak.upgrade() {
                let cat = catalog_filter_scope(&ui);
                let mut current = get_category_filters(&filters, &cat);
                current.genre.clear();
                current.genre_id.clear();
                current.studio.clear();
                current.studio_id.clear();
                current.performer.clear();
                current.performer_id.clear();
                set_category_filters(&filters, &cat, current.clone());
                sync_catalog_filters_to_ui(&ui, &cat, &current);
                refresh_active_catalog(&ui);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let filters = catalog_filters.clone();
        ui.on_set_catalog_text_filter(move |key, value| {
            let Some(ui) = weak.upgrade() else { return };
            let cat = catalog_filter_scope(&ui);
            let mut current = get_category_filters(&filters, &cat);
            let text = value.trim().to_string();
            // A genre tile opened from search results leaves search mode
            // first; otherwise refresh_active_catalog refetches the applied
            // query with the genre as a hidden filter and the category
            // listing can never open.
            let leave_search_for_genre = key.as_str() == "genre"
                && ui.get_catalog_category_drilldown()
                && ui.get_is_catalog_search_results();
            let leave_drilldown =
                key.as_str() == "genre" && text.is_empty() && ui.get_catalog_category_drilldown();
            match key.as_str() {
                "genre" => {
                    current.genre = text.clone();
                    if text.is_empty() {
                        current.genre_id.clear();
                    }
                }
                "studio" => {
                    current.studio = text.clone();
                    if text.is_empty() {
                        current.studio_id.clear();
                    }
                }
                "performer" => {
                    current.performer = text.clone();
                    if text.is_empty() {
                        current.performer_id.clear();
                    }
                }
                _ => return,
            }
            set_category_filters(&filters, &cat, current.clone());
            sync_catalog_filters_to_ui(&ui, &cat, &current);
            if leave_drilldown {
                ui.set_catalog_category_drilldown(false);
                ui.set_catalog_genre_query("".into());
            }
            if leave_search_for_genre {
                // Load the listing before clearing the search state:
                // filter_category snapshots the search page while its
                // counters are intact, then resets the search flags.
                ui.invoke_filter_category(ui.get_active_category());
                CatalogSearchState::cleared().apply(&ui);
                return;
            }
            refresh_active_catalog(&ui);
        });
    }
    {
        let weak = ui.as_weak();
        let filters = catalog_filters.clone();
        ui.on_clear_catalog_filters(move || {
            let Some(ui) = weak.upgrade() else { return };
            // "Reset filters" is exactly that: the query and the fact that the
            // user is looking at search results stay untouched, so the field,
            // the counter and the results keep describing one state.
            let cat = catalog_filter_scope(&ui);
            let default_filters = CatalogFilters::default();
            set_category_filters(&filters, &cat, default_filters.clone());
            sync_catalog_filters_to_ui(&ui, &cat, &default_filters);
            refresh_active_catalog(&ui);
        });
    }
}

/// A search issued inside a specialized screen stays scoped to that screen
/// instead of starting a global multi-source search. Returns whether the query
/// was handled here.
fn apply_scoped_search(
    ui: &MainWindow,
    query: &str,
    local_store: &LocalStore,
    current_category: &str,
) -> bool {
    if ui.get_catalog_category_drilldown() {
        ui.set_search_query(query.into());
        ui.set_search_applied_query(query.into());
        let search_context = active_search_context(ui);
        if !query.is_empty() {
            let _ = local_store.add_search_query_context(&search_context, query);
        }
        refresh_recent_searches_for_context(ui, local_store);
        ui.invoke_filter_category("Latest".into());
        return true;
    }
    if matches!(
        current_category,
        "Studios" | "Categories" | "Favorites" | "Watch History" | "Continue Watching" | "Resume"
    ) {
        ui.set_search_query(query.into());
        ui.set_search_applied_query(query.into());
        let search_context = active_search_context(ui);
        if !query.is_empty() {
            let _ = local_store.add_search_query_context(&search_context, query);
        }
        refresh_recent_searches_for_context(ui, local_store);
        ui.invoke_filter_category(current_category.into());
        return true;
    }
    if current_category == "Performers" {
        ui.set_performer_search_query(query.into());
        ui.set_search_applied_query(query.into());
        if !query.is_empty() {
            let _ = local_store.add_search_query_context("performers", query);
        }
        refresh_recent_searches_for_context(ui, local_store);
        ui.invoke_filter_category("Performers".into());
        return true;
    }
    false
}

fn install_navigation_and_auth_handlers(ui: &MainWindow, ctx: &AppContext) {
    install_screen_navigation_handlers(ui, ctx);
    install_auth_handlers(ui, ctx);
}

fn install_home_handlers(
    ui: &MainWindow,
    ctx: &AppContext,
    catalog_views: &Rc<RefCell<std::collections::HashMap<String, CatalogViewSnapshot>>>,
) {
    install_home_random_filter_handler(ui);
    install_home_category_handlers(ui, ctx);
    install_home_refresh_handler(ui, ctx, catalog_views);
}

/// Remembers the unwatched-only choice and rebuilds Home with it.
fn install_home_random_filter_handler(ui: &MainWindow) {
    let weak = ui.as_weak();
    let weak_for_toggle = weak.clone();
    ui.on_toggle_home_random_filter(move || {
        let Some(ui) = weak_for_toggle.upgrade() else {
            return;
        };
        ui.set_home_random_unwatched_only(!ui.get_home_random_unwatched_only());
        ui.invoke_refresh_home();
    });
}

/// Loads the selectable Home categories and persists the chosen shelves.
fn install_home_category_handlers(ui: &MainWindow, ctx: &AppContext) {
    let credential_store = ctx.credential_store.clone();
    let local_store = ctx.local_store.clone();
    let weak = ui.as_weak();
    let weak_for_categories = weak.clone();
    let credential_store_for_categories = credential_store.clone();
    let local_store_for_categories = local_store.clone();
    ui.on_refresh_home_categories(move || {
        let Some(ui) = weak_for_categories.upgrade() else {
            return;
        };
        let Some(session) = credential_store_for_categories.get().ok().flatten() else {
            set_home_category_options(&ui, &[], &[]);
            return;
        };
        let weak = weak_for_categories.clone();
        let local_store = local_store_for_categories.clone();
        std::thread::spawn(move || {
            let categories = match AdultHubClient::new(&session.server_url)
                .map(|client| client.with_token(&session.access_token))
            {
                Ok(client) => cached_home_categories(&client, &session).unwrap_or_default(),
                Err(_) => Vec::new(),
            };
            let selected = resolve_home_category_ids(&categories, &local_store);
            slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    set_home_category_options(&ui, &categories, &selected);
                }
            })
            .ok();
        });
    });
    {
        let weak = weak.clone();
        let local_store = local_store.clone();
        ui.on_toggle_home_category(move |category_id| {
            let Some(ui) = weak.upgrade() else { return };
            let id = category_id.to_string();
            let mut selected = local_store
                .get_home_categories()
                .ok()
                .flatten()
                .unwrap_or_default();
            if let Some(index) = selected.iter().position(|selected_id| selected_id == &id) {
                selected.remove(index);
            } else {
                selected.push(id);
            }
            if let Err(error) = local_store.set_home_categories(Some(&selected)) {
                ui.set_status(format!("Could not save home categories: {error}").into());
                ui.set_status_color(slint::Color::from_rgb_u8(244, 67, 54));
                return;
            }
            ui.invoke_refresh_home_categories();
            ui.invoke_refresh_home();
        });
    }
}

/// Synthesize a fallback `TvItem` for built-in sample or Telegram IDs when absent from cache.
pub(crate) fn synthesize_item_from_id(id: &str) -> Option<TvItem> {
    if id == "sample" {
        Some(sample_catalog_tv_items()[0].clone())
    } else {
        id.strip_prefix("telegram:").map(|prov_id| TvItem {
            id: id.to_string(),
            title: format!("Telegram video {prov_id}"),
            genres: vec!["Telegram".into()],
            provider_video_id: Some(prov_id.to_string()),
            source_provider: Some("telegram".into()),
            container: Some("mp4".into()),
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests;
