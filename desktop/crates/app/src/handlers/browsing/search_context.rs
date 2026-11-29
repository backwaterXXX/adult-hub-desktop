//! Search-context labels, recent-search bookkeeping and result sectioning.
use super::*;

/// A response may only touch the UI when it belongs to the newest request.
pub(super) fn is_current_response(request_id: u64, generation: u64) -> bool {
    generation == request_id
}

pub(super) fn catalog_generation_is_current(generation: &AtomicU64, request_id: u64) -> bool {
    is_current_response(request_id, generation.load(Ordering::SeqCst))
}

pub(super) fn search_context(screen: &str, category: &str, drilldown: bool) -> &'static str {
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

pub(super) fn resolved_search_context(
    screen: &str,
    category: &str,
    drilldown: bool,
    genre: &str,
) -> String {
    match search_context(screen, category, drilldown) {
        "category_drilldown" => format!("category:{genre}"),
        context => context.to_string(),
    }
}

pub(crate) fn search_context_label(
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

pub(crate) fn active_search_context(ui: &MainWindow) -> String {
    resolved_search_context(
        ui.get_active_screen().as_str(),
        ui.get_active_category().as_str(),
        ui.get_catalog_category_drilldown(),
        ui.get_catalog_genre_query().as_str(),
    )
}

pub(crate) fn refresh_recent_searches_for_context(ui: &MainWindow, store: &LocalStore) {
    let ctx = active_search_context(ui);
    let items = store
        .get_search_history_context(&ctx, 8)
        .unwrap_or_default();
    set_recent_searches(ui, items);
}

pub(super) fn set_recent_searches(ui: &MainWindow, searches: Vec<String>) {
    let items: Vec<slint::SharedString> = searches.into_iter().map(Into::into).collect();
    ui.set_recent_searches(Rc::new(slint::VecModel::from(items)).into());
}

pub(super) fn search_result_counts(items: &[TvItem]) -> (usize, usize, usize, usize, usize) {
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

pub(super) fn set_search_sections(ui: &MainWindow, cards: &[VideoCardData]) {
    crate::catalog::set_search_sections(ui, cards.iter().cloned());
}

/// Whether a card belongs to the flat search tab `kind`. Untyped kinds ("all")
/// keep every card.
pub(super) fn card_matches_search_filter(card: &VideoCardData, kind: &str) -> bool {
    crate::catalog::search_filter_bucket(kind)
        .is_none_or(|bucket| crate::catalog::search_section_bucket(&card.provider) == bucket)
}
