//! Publishing a fetched page: replace or keep, counters and failure bookkeeping.

use super::super::search_context::catalog_generation_is_current;
use super::super::state::CatalogPageState;
use super::super::*;
use super::fetch::CategoryPageData;

/// The count the grid reports for a freshly fetched page. While more pages
/// exist the server total is authoritative; on the last page only the loaded
/// cards can be counted.
pub(crate) fn catalog_total_for_page(has_more: bool, server_total: usize, loaded: usize) -> usize {
    if has_more { server_total } else { loaded }
}

/// Publishes a fetched page: caches first, then the grid and its counters, so
/// the UI never shows a total that belongs to a different page.
pub(super) fn apply_category_page(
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
    // Server capability, learned from this response: when an old server cannot
    // filter by year/resolution/recency, the chips are withdrawn instead of
    // showing a restriction the list does not have.
    if let Some(available) = data.extended_filters_available {
        ui.set_catalog_extended_filters_available(available);
    }
    if let Some(effective) = data.effective_filters.clone() {
        page_state.filters = effective.clone();
        sync_catalog_filters_to_ui(ui, cat_label, &effective);
        ui.set_status("This server does not support year, resolution or recency filters".into());
        ui.set_status_color(slint::Color::from_rgb_u8(230, 180, 90));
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
    // Keep the shuffle sequence with the page state: the next page, a return
    // from the player and a restored snapshot must all stay in the same run.
    if data.random_seed.is_some() {
        page_state.random_seed = data.random_seed;
    }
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
pub(super) fn log_first_page_failure(page: &CatalogPageState, start_index: usize, error: &str) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_catalog_page_keeps_the_existing_tiles() {
        // A 500 on the first page must not empty the grid: the tiles already shown
        // stay, and the message is what the banner offers a Retry for.
        assert_eq!(
            page_publish_action(Some("api error (HTTP 500): backend exploded")),
            PagePublish::Keep {
                error: "api error (HTTP 500): backend exploded"
            }
        );
        assert_eq!(
            page_publish_action(Some("  could not reach the server  ")),
            PagePublish::Keep {
                error: "could not reach the server"
            }
        );
    }

    #[test]
    fn successful_catalog_page_replaces_the_existing_tiles() {
        // No error: the fetched page replaces the grid.
        assert_eq!(page_publish_action(None), PagePublish::Replace);
        // Blank messages are not errors.
        assert_eq!(page_publish_action(Some("   ")), PagePublish::Replace);
    }

    #[test]
    fn reported_total_uses_the_server_count_only_while_more_pages_exist() {
        // Mid-pagination the server total is the only number that covers the rest.
        assert_eq!(catalog_total_for_page(true, 5_000, 50), 5_000);
        // On the last page the server total can lag behind the loaded cards.
        assert_eq!(catalog_total_for_page(false, 900, 950), 950);
        assert_eq!(catalog_total_for_page(false, 0, 12), 12);
    }

    #[test]
    fn catalog_count_without_local_facets_reports_the_server_total() {
        // No local facet: "12 of 500" is the honest header.
        assert_eq!(
            catalog_count_label(12, 500, false),
            CatalogCount::Exact {
                loaded: 12,
                total: 500
            }
        );
    }

    #[test]
    fn catalog_count_with_local_facets_only_reports_loaded_rows() {
        // A duration bucket or "unwatched" drops rows the server counted, so the
        // server total no longer describes the grid and must not be shown.
        assert_eq!(
            catalog_count_label(12, 500, true),
            CatalogCount::Approximate { loaded: 12 }
        );
        assert!(catalog_count_label(12, 500, true).is_filtered());
        assert!(!catalog_count_label(12, 500, false).is_filtered());
        // The support log has to say which variant was on screen.
        assert_eq!(catalog_count_label(12, 500, true).describe(), "12+");
    }

    #[test]
    fn catalog_count_never_reports_a_total_below_the_loaded_rows() {
        // A stale server total must not render "12 of 5".
        assert_eq!(
            catalog_count_label(12, 5, false),
            CatalogCount::Exact {
                loaded: 12,
                total: 12
            }
        );
    }

    #[test]
    fn catalog_count_of_an_empty_page_is_empty() {
        assert_eq!(catalog_count_label(0, 500, false), CatalogCount::Empty);
        assert_eq!(catalog_count_label(0, 500, true), CatalogCount::Empty);
    }

    #[test]
    fn failed_first_page_keeps_tiles_and_stops_every_spinner() {
        // Keep must leave the previous tiles alone and clear both loading flags,
        // otherwise the header keeps a spinner forever after an HTTP 500.
        let outcome = page_failure_outcome();
        assert!(outcome.keep_tiles, "a failed page must not blank the grid");
        assert!(
            !outcome.loading_catalog,
            "the first page is not in flight any more"
        );
        assert!(!outcome.loading_more, "nothing is being appended");
        assert!(
            !outcome.has_more,
            "a list that never loaded must not accept another page"
        );
    }

    #[test]
    fn successful_retry_clears_the_page_error_banner() {
        // Retry replaces the page; only a replacement may clear the banner.
        assert!(page_publish_action(None).clears_page_error());
        assert!(!page_publish_action(Some("api error (HTTP 500)")).clears_page_error());
    }
}
