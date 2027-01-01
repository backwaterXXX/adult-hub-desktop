//! Building and fetching one catalog page request.

use super::super::fetch::get_catalog_page_with_empty_page_fetch;
use super::super::*;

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
/// the snapshot the click was meant to leave. Random also reshuffles on
/// explicit tab selection, but Back keeps the previous draw.
pub(crate) fn is_category_reclick_refresh(
    category: &str,
    active_screen: &str,
    active_category: &str,
    drilldown: bool,
    search_query: &str,
    restoring_random: bool,
) -> bool {
    !restoring_random
        && (category == "Random"
            || (active_screen == "browse"
                && active_category == category
                && !drilldown
                && search_query.is_empty()))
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
pub(super) struct CategoryPageRequest {
    pub(super) category: String,
    pub(super) query: String,
    pub(super) filters: CatalogFilters,
    pub(super) performers_photo_only: bool,
    pub(super) performer_letter: String,
}

/// One fetched page plus the auth material the UI needs afterwards.
#[derive(Default)]
pub(super) struct CategoryPageData {
    pub(super) raw_items: Vec<TvItem>,
    pub(super) display_items: Vec<TvItem>,
    pub(super) next_start: usize,
    pub(super) total_count: usize,
    pub(super) has_more: bool,
    pub(super) supplemental_total: usize,
    /// Seed of the shuffle sequence this page belongs to, if it is a random
    /// page. Stored in the page state so paging and Back reuse one sequence.
    pub(super) random_seed: Option<String>,
    /// Whether the server applies the 0.8.0 filters itself. `None` while the
    /// version is still unknown, so the UI keeps its current state.
    pub(super) extended_filters_available: Option<bool>,
    /// Replacement filters when unsupported extended filters had to be dropped.
    pub(super) effective_filters: Option<CatalogFilters>,
    pub(super) image_server: Option<String>,
    pub(super) token_for_refresh: Option<String>,
    pub(super) is_unauth: bool,
    pub(super) error_message: Option<String>,
}

/// Runs on a worker thread: session lookup, a single token refresh on 401,
/// paging, then the studio/performer post-filters.
pub(super) fn fetch_category_page(
    ctx: &AppContext,
    credential_store: &adult_hub_storage::CredentialStore,
    local_store: &LocalStore,
    request: &CategoryPageRequest,
    stale: &dyn Fn() -> bool,
) -> CategoryPageData {
    // The version probe, the first page and the 401 retry are three requests
    // for a tab `apply_category_page` is already going to throw away.
    if stale() {
        return CategoryPageData::default();
    }

    let cat = request.category.as_str();
    let query = request.query.as_str();
    let performers_photo_only = request.performers_photo_only;
    let mut is_unauth = false;

    // The 0.8.0 filters and discovery have no capability flag, so the reported
    // server version is the only honest signal. It is read once per session;
    // until then the cache stays empty and nothing is claimed either way.
    let mut extended_filters_available = None;
    if let Some(session) = credential_store.get().ok().flatten() {
        if capabilities::cached_capabilities(&ctx.catalog_capabilities).is_none() {
            if let Ok(client) = adult_hub_client::AdultHubClient::new(&session.server_url) {
                if let Ok(version) = client.discover_version() {
                    capabilities::remember_capabilities(
                        &ctx.catalog_capabilities,
                        capabilities::capabilities_for_version(&version.server_version),
                    );
                    // The same answer says which quality-metrics contract this
                    // server accepts; it is cached for this account only.
                    crate::quality_metrics::remember_from_version(
                        &ctx.quality_metrics,
                        &crate::quality_metrics::scope_key(&session.server_url, &session.username),
                        &version,
                    );
                }
            }
        }
        if let Some(caps) = capabilities::cached_capabilities(&ctx.catalog_capabilities) {
            extended_filters_available = Some(caps.extended_filters);
        }
    }

    let mut image_auth = None;
    let mut error_message: Option<String> = None;
    let (raw_items, next_start, total_count, has_more, supplemental_total, random_seed) =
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
                // Opening the tab starts a fresh shuffle sequence; paging and
                // returning from a film reuse the seed stored in the page state.
                None,
                stale,
            );
            // A superseded worker gets an empty `Ok` from the fetch above, so it
            // never reaches this branch and spends no token refresh.
            if result
                .as_ref()
                .err()
                .is_some_and(CatalogError::is_unauthorized)
            {
                match crate::download::refresh_adult_hub_session_if_current(ctx, &session) {
                    Ok(updated) => {
                        session = updated;
                        image_auth =
                            Some((session.server_url.clone(), session.access_token.clone()));
                        // The retry costs nothing once the tab has moved on:
                        // `get_catalog_page` answers a superseded worker without
                        // sending a request.
                        result = get_catalog_page_with_empty_page_fetch(
                            &session,
                            local_store,
                            cat,
                            query,
                            0,
                            request.filters.clone(),
                            performers_photo_only,
                            None,
                            stale,
                        );
                    }
                    Err(error) => {
                        is_unauth = error.requires_sign_in()
                            && credential_store
                                .get()
                                .ok()
                                .flatten()
                                .is_some_and(|current| {
                                    current.access_token == session.access_token
                                });
                    }
                }
            }
            match result {
                Ok(page) => (
                    page.items,
                    page.next_start,
                    page.total_count,
                    page.has_more,
                    page.supplemental_total,
                    page.random_seed,
                ),
                Err(error) => {
                    error_message = Some(if error.is_unauthorized() && !is_unauth {
                        "Could not renew the Adult Hub session. Check the connection and retry."
                            .into()
                    } else {
                        error.to_string()
                    });
                    (Vec::new(), 0, 0, false, 0, None)
                }
            }
        } else {
            (Vec::new(), 0, 0, false, 0, None)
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
    // A saved filter the server cannot apply is cleared instead of being sent
    // blindly: a chip that changes nothing must not look applied.
    let mut effective_filters = None;
    if extended_filters_available == Some(false) && request.filters.uses_extended() {
        let mut cleared = request.filters.clone();
        cleared.clear_extended();
        effective_filters = Some(cleared);
    }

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
        random_seed,
        extended_filters_available,
        effective_filters,
        image_server,
        token_for_refresh,
        is_unauth,
        error_message,
    }
}
