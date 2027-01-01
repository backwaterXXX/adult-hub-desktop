//! Loading more pages: the scroll gate, the merge and the paging installer.

use super::super::fetch::get_catalog_page_with_empty_page_fetch;
use super::super::items::reported_catalog_total;
use super::super::search_context::{
    card_matches_search_filter, catalog_generation_is_current, search_result_counts,
    set_search_sections,
};
use super::super::state::CatalogPageState;
use super::super::*;
use super::CatalogBrowseDeps;

/// Outcome of a `load_more_catalog` request before any network work starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoadMoreGate {
    /// A failure banner is showing and this was not an explicit Retry click.
    Failed,
    /// A page request is already in flight.
    InFlight,
    /// The tab is being rebuilt, so the page this call would read belongs to
    /// the view that is being replaced.
    Rebuilding,
    /// The catalog holds no further pages.
    Exhausted,
    /// The next page may be fetched.
    Proceed,
}

/// Gates the prefetch. Only the banner's Retry bypasses the failure gate and
/// the exhausted flag, so scroll-driven calls cannot hammer a broken endpoint.
///
/// A tab that is being rebuilt gates the prefetch as well: the page state the
/// call would read still belongs to the previous view, and appending it to the
/// grid of the new one mixes two views — and, on the Random tab, two shuffle
/// sequences.
pub(crate) fn load_more_gate(
    more_error: &str,
    force_retry: bool,
    loading_more: bool,
    has_more: bool,
    rebuilding: bool,
) -> LoadMoreGate {
    if !more_error.is_empty() && !force_retry {
        return LoadMoreGate::Failed;
    }
    if loading_more {
        return LoadMoreGate::InFlight;
    }
    if rebuilding {
        return LoadMoreGate::Rebuilding;
    }
    if !has_more && !force_retry {
        return LoadMoreGate::Exhausted;
    }
    LoadMoreGate::Proceed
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
pub(super) fn install_catalog_paging_handlers(ui: &MainWindow, deps: &CatalogBrowseDeps) {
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
                    ui.get_is_loading_catalog(),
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
                // A follow-up page abandons its remaining calls as soon as
                // `request_id` stops being current.
                let stale = || !catalog_generation_is_current(&catalog_generation, request_id);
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
                            requested_page.random_seed.as_deref(),
                            &stale,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::browsing::state::CatalogPageState;
    use crate::handlers::browsing::tests::{catalog_ids, catalog_item, studio_item};

    #[test]
    fn load_more_catalog_gate_stops_scrolling_after_a_failure() {
        // A failure banner keeps the scroll-driven prefetch away from the endpoint.
        assert_eq!(
            load_more_gate(
                "Could not load more items: timeout",
                false,
                false,
                true,
                false
            ),
            LoadMoreGate::Failed
        );
        // Only the banner's Retry gets through, even when the list looked exhausted.
        assert_eq!(
            load_more_gate(
                "Could not load more items: timeout",
                true,
                false,
                false,
                false
            ),
            LoadMoreGate::Proceed
        );
        // An in-flight page is never requested twice.
        assert_eq!(
            load_more_gate("", false, true, true, false),
            LoadMoreGate::InFlight
        );
        // The final page leaves `has_more` false until a retry forces another try.
        assert_eq!(
            load_more_gate("", false, false, false, false),
            LoadMoreGate::Exhausted
        );
        assert_eq!(
            load_more_gate("", false, true, false, false),
            LoadMoreGate::InFlight
        );
        assert_eq!(
            load_more_gate("", false, false, true, false),
            LoadMoreGate::Proceed
        );
    }

    #[test]
    fn load_more_catalog_gate_stays_out_of_a_tab_that_is_being_rebuilt() {
        // The page state a scroll would read still belongs to the previous view
        // while the tab is being rebuilt: appending it would mix two views.
        assert_eq!(
            load_more_gate("", false, false, true, true),
            LoadMoreGate::Rebuilding
        );
        // Not even the banner's Retry may read a page of the view that is being
        // replaced.
        assert_eq!(
            load_more_gate(
                "Could not load more items: timeout",
                true,
                false,
                true,
                true
            ),
            LoadMoreGate::Rebuilding
        );
        // An in-flight page still wins over the rebuild.
        assert_eq!(
            load_more_gate("", false, true, true, true),
            LoadMoreGate::InFlight
        );
    }

    #[test]
    fn load_more_catalog_retry_clears_the_failure_and_marks_the_page_in_flight() {
        let mut paging = CatalogPageState {
            category: "Latest".into(),
            next_start: 50,
            ..Default::default()
        };
        // Page one failed: the handler keeps the loaded cards and stops paging.
        let mut error = "Could not load more items: connection reset".to_string();
        paging.has_more = false;
        assert_eq!(
            load_more_gate(&error, false, paging.loading_more, paging.has_more, false),
            LoadMoreGate::Failed
        );
        // Retry clears the banner, so the gate lets one forced request through.
        error.clear();
        assert_eq!(
            load_more_gate(&error, true, paging.loading_more, paging.has_more, false),
            LoadMoreGate::Proceed
        );
        // The handler then marks the page in flight before it spawns the worker.
        paging.has_more = true;
        paging.loading_more = true;
        assert_eq!(
            load_more_gate(&error, false, paging.loading_more, paging.has_more, false),
            LoadMoreGate::InFlight
        );
        assert_eq!(paging.next_start, 50);
    }

    #[test]
    fn load_more_catalog_merge_skips_records_already_delivered() {
        // The server pages by offset, so an item can arrive twice when the catalog
        // shifts between requests; the grid must not grow duplicates.
        let mut cached = vec![catalog_item("a", "A"), catalog_item("b", "B")];
        merge_browse_page(
            "Latest",
            &mut cached,
            vec![catalog_item("b", "B"), catalog_item("c", "C")],
        );
        assert_eq!(catalog_ids(&cached), vec!["a", "b", "c"]);
    }

    #[test]
    fn load_more_catalog_merge_keeps_one_card_per_studio() {
        let mut cached = vec![studio_item("first", "Vixen")];
        merge_browse_page("Studios", &mut cached, vec![studio_item("second", "vixen")]);
        assert_eq!(
            cached.len(),
            1,
            "the studios grid must not show the same studio twice"
        );
        assert!(
            cached[0].tags.contains(&"alias_id:second".to_string()),
            "the folded card keeps the merged record reachable"
        );
        // The same page is appended record-by-record outside the studios tab.
        let mut plain = vec![studio_item("first", "Vixen")];
        merge_browse_page("Latest", &mut plain, vec![studio_item("second", "vixen")]);
        assert_eq!(catalog_ids(&plain), vec!["first", "second"]);
    }
}
