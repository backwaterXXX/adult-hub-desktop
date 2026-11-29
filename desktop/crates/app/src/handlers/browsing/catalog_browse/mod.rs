//! Catalog paging and browse: page fetch/apply, the paging gate, and the
//! browse/paging/play installers. Shared catalog state stays in `super`.

use super::state::CatalogPageState;
use super::*;

mod fetch;
mod handlers;
mod paging;
mod publish;
mod retry;

pub(super) use handlers::install_catalog_browse_handlers;

#[cfg(test)]
pub(crate) use fetch::{category_loading_message, category_query, is_category_reclick_refresh};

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
