//! The browsing handler state bundle and the per-page/view state it carries.
use super::*;

/// Every piece of catalog-search state that must change together when the user
/// leaves a search (the central "Clear search" action). The edited field text,
/// the applied query and the results state are tracked separately on purpose:
/// clearing one without the others desynchronizes the field, the counter and
/// the list. History (`search_history` rows) is deliberately not part of this
/// state — clearing the current query must not erase remembered searches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CatalogSearchState {
    pub(super) typed_query: String,
    pub(super) applied_query: String,
    pub(super) in_results: bool,
    pub(super) error_message: String,
    pub(super) all_has_more: bool,
    pub(super) all_total_count: i32,
    pub(super) results_filter: String,
}

impl CatalogSearchState {
    pub(super) fn cleared() -> Self {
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

    pub(super) fn apply(&self, ui: &MainWindow) {
        ui.set_search_query(self.typed_query.as_str().into());
        ui.set_search_applied_query(self.applied_query.as_str().into());
        ui.set_is_catalog_search_results(self.in_results);
        ui.set_search_error_message(self.error_message.as_str().into());
        ui.set_search_all_has_more(self.all_has_more);
        ui.set_search_all_total_count(self.all_total_count);
        ui.set_search_results_filter(self.results_filter.as_str().into());
    }
}

#[derive(Clone, Default)]
pub(super) struct CatalogPageState {
    pub(super) category: String,
    pub(super) query: String,
    pub(super) drilldown: bool,
    /// True only for the global multi-source search results view. Scoped
    /// searches keep a query but continue through the category paging path.
    pub(super) is_search: bool,
    pub(super) library_id: String,
    pub(super) next_start: usize,
    pub(super) has_more: bool,
    pub(super) loading_more: bool,
    pub(super) filters: CatalogFilters,
    pub(super) supplemental_total: usize,
    /// Shuffle sequence the Random tab is currently paging through. Kept in the
    /// page state (and therefore in the view cache) so returning from a film
    /// resumes the same sequence instead of drawing a new one.
    pub(super) random_seed: Option<String>,
}

/// Server-reported match totals per result type for a search. Zero means
/// "unknown" and falls back to the loaded count at publish time. Channels
/// are returned in full by the Resolver, so their loaded count is the total.
#[derive(Clone, Copy, Default)]
pub(super) struct SearchTypeTotals {
    pub(super) movie: usize,
    pub(super) performer: usize,
    pub(super) studio: usize,
    pub(super) tag: usize,
    pub(super) channel: usize,
}

#[derive(Clone)]
pub(super) struct CatalogViewSnapshot {
    pub(super) cards: Vec<VideoCardData>,
    pub(super) items: Vec<TvItem>,
    pub(super) page: CatalogPageState,
    pub(super) cached_at: std::time::Instant,
    pub(super) total_count: i32,
    pub(super) has_more: bool,
    pub(super) scroll_y: f32,
    pub(super) anchor_index: i32,
    pub(super) anchor_screen_y: f32,
    pub(super) more_error: String,
    pub(super) is_search: bool,
    pub(super) search_query: String,
    pub(super) search_applied_query: String,
    pub(super) search_error: String,
    pub(super) search_results_filter: String,
    pub(super) search_movie_count: i32,
    pub(super) search_performer_count: i32,
    pub(super) search_studio_count: i32,
    pub(super) search_tag_count: i32,
    pub(super) search_channel_count: i32,
    pub(super) search_movie_total: i32,
    pub(super) search_performer_total: i32,
    pub(super) search_studio_total: i32,
    pub(super) search_tag_total: i32,
    pub(super) search_channel_total: i32,
    pub(super) search_all_has_more: bool,
    pub(super) search_all_total_count: i32,
}

#[derive(Clone)]
pub(super) struct BrowsingHandlerState {
    pub(super) catalog_generation: Arc<AtomicU64>,
    pub(super) search_debounce_generation: Arc<AtomicU64>,
    pub(super) performer_search_generation: Arc<AtomicU64>,
    pub(super) catalog_paging: Arc<Mutex<CatalogPageState>>,
    pub(super) catalog_views: Rc<RefCell<std::collections::HashMap<String, CatalogViewSnapshot>>>,
    pub(super) catalog_filters: Arc<Mutex<std::collections::HashMap<String, CatalogFilters>>>,
    pub(super) catalog_filter_options: Arc<Mutex<Vec<CatalogFilterChoice>>>,
}

/// The half of the browsing state that can cross a thread boundary.
///
/// A sign-in completes on a worker thread and must reset the state on the UI
/// thread, so the parts it needs have to be `Send`. The view snapshots are not
/// (`VideoCardData` holds UI models), and they are cleared on the UI thread that
/// starts the attempt instead.
#[derive(Clone)]
pub(super) struct SessionScopedBrowserState {
    pub(super) catalog_generation: Arc<AtomicU64>,
    pub(super) search_debounce_generation: Arc<AtomicU64>,
    pub(super) performer_search_generation: Arc<AtomicU64>,
    pub(super) catalog_paging: Arc<Mutex<CatalogPageState>>,
    pub(super) catalog_filters: Arc<Mutex<std::collections::HashMap<String, CatalogFilters>>>,
    pub(super) catalog_filter_options: Arc<Mutex<Vec<CatalogFilterChoice>>>,
}

impl BrowsingHandlerState {
    pub(super) fn session_scoped(&self) -> SessionScopedBrowserState {
        SessionScopedBrowserState {
            catalog_generation: self.catalog_generation.clone(),
            search_debounce_generation: self.search_debounce_generation.clone(),
            performer_search_generation: self.performer_search_generation.clone(),
            catalog_paging: self.catalog_paging.clone(),
            catalog_filters: self.catalog_filters.clone(),
            catalog_filter_options: self.catalog_filter_options.clone(),
        }
    }

    pub(super) fn new(local_store: &LocalStore) -> Self {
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
