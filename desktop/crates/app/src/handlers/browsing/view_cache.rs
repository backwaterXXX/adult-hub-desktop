//! Catalog view cache: the key it is stored under and the save/restore pair.
use super::*;

use super::search_context::set_search_sections;
use super::state::CatalogPageState;

pub(super) fn catalog_view_key(page: &CatalogPageState) -> String {
    format!(
        "{}\0{}\0{}\0{}\0{}\0{:?}",
        page.library_id, page.category, page.query, page.drilldown, page.is_search, page.filters
    )
}

/// Drops the remembered views of one tab when an explicit re-click means
/// "show it again from the server". Keys start with the library id, never with
/// the category, so the stored category is the only field that can find a tab's
/// own views. A search snapshot belongs to the search screen and stays.
pub(super) fn evict_category_views(
    views: &Rc<RefCell<std::collections::HashMap<String, CatalogViewSnapshot>>>,
    category: &str,
) {
    views
        .borrow_mut()
        .retain(|_, snapshot| snapshot.is_search || snapshot.page.category != category);
}

/// Drop the remembered field text from every stored view of `category` after
/// an explicit "Clear search" so the old query does not reappear on restore.
pub(super) fn clear_saved_view_queries(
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
pub(super) fn save_catalog_view(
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
    let mut views = views.borrow_mut();
    // A snapshot the TTL has already passed can never be restored —
    // `restore_catalog_view` discards it — so saving a view drops those rows
    // instead of carrying them for the rest of the session.
    views.retain(|_, snapshot| {
        snapshot.is_search
            || snapshot.page.category == "Random"
            || snapshot.cached_at.elapsed() <= CATALOG_CACHE_TTL
    });
    views.insert(catalog_view_key(&page), snapshot);
}

pub(super) fn restore_catalog_view(
    ui: &MainWindow,
    key: &str,
    paging: &Arc<Mutex<CatalogPageState>>,
    cached_items: &Arc<Mutex<Vec<TvItem>>>,
    views: &Rc<RefCell<std::collections::HashMap<String, CatalogViewSnapshot>>>,
    generation: &Arc<AtomicU64>,
    search_generation: &Arc<AtomicU64>,
) -> Option<(u64, Vec<VideoCardData>)> {
    let snapshot = views.borrow().get(key).cloned()?;
    // Random's saved draw should survive a whole playback session.
    if !snapshot.is_search
        && snapshot.page.category != "Random"
        && snapshot.cached_at.elapsed() > CATALOG_CACHE_TTL
    {
        views.borrow_mut().remove(key);
        return None;
    }
    let request_id = generation.fetch_add(1, Ordering::SeqCst) + 1;
    search_generation.fetch_add(1, Ordering::SeqCst);
    let mut page = snapshot.page.clone();
    page.loading_more = false;
    let local_facets = page.filters.duration != 0 || page.filters.unwatched;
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
    ui.set_catalog_count_is_filtered(local_facets);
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
