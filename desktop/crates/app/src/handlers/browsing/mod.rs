use super::home_categories::{
    cached_home_categories, catalog_lookup_id, clear_home_categories_cache,
    has_unresolved_raw_title, resume_title_needs_hydration,
};
use crate::catalog::{
    append_catalog_page, filter_catalog_items, refresh_catalog_thumbnails_async,
    sample_catalog_tv_items, set_catalog, tv_item_to_card, tv_item_to_card_for_server,
};
use crate::context::AppContext;
use crate::{
    HomeCategoryOption, HomeCategoryShelfData, HomeDiscoveryShelfData, MainWindow, VideoCardData,
};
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
pub(crate) mod capabilities;
mod catalog_browse;
pub(crate) mod discovery;
mod fetch;
mod filters;
mod home;
mod home_refresh;
mod items;
mod navigation;
mod random;
mod search;
mod search_context;
mod state;
mod view_cache;

use auth::install_auth_handlers;
use catalog_browse::install_catalog_browse_handlers;
pub(crate) use filters::duration_bucket_accepts;
use filters::*;
pub use home::restore_saved_home_data;
use home::{
    resolve_home_category_ids, set_home_category_options, set_home_discovery_shelves,
    set_home_shelves,
};
use home_refresh::install_home_refresh_handler;
pub(crate) use items::synthesize_item_from_id;
pub use navigation::current_nav_destination;
use navigation::install_screen_navigation_handlers;
use random::random_catalog_page;
use search::{install_search_handlers, install_search_result_filter_handler};
use search_context::catalog_generation_is_current;
pub(crate) use search_context::{
    active_search_context, refresh_recent_searches_for_context, search_context_label,
};
use state::{
    BrowsingHandlerState, CatalogPageState, CatalogSearchState, CatalogViewSnapshot,
    SessionScopedBrowserState,
};
// Re-exported for `tests`, which reach these through `use super::*`.
#[cfg(test)]
use items::{
    is_legacy_telegram_hash_id, item_matches_query, legacy_catalog_category,
    reported_catalog_total, resume_item_id,
};
#[cfg(test)]
use navigation::take_browse_refresh_skip;
#[cfg(test)]
use search::search_is_stale;
#[cfg(test)]
use search_context::{
    is_current_response, resolved_search_context, search_context, search_result_counts,
};
#[cfg(test)]
use view_cache::{catalog_view_key, clear_saved_view_queries, evict_category_views};

// Re-exported for `tests`, which reach these through `use super::*`.
#[cfg(test)]
pub(crate) use catalog_browse::{
    category_loading_message, category_query, is_category_reclick_refresh,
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

fn catalog_filter_scope(ui: &MainWindow) -> String {
    filter_scope_for(
        ui.get_is_catalog_search_results(),
        ui.get_catalog_category_drilldown(),
        &ui.get_active_category(),
    )
}

/// The scope whose chips a screen edits: a search lists videos, and a
/// drill-down is still the video list, so both edit the "Latest" set. Every
/// other tab edits its own chips.
pub(super) fn filter_scope_for(
    is_search_results: bool,
    drilldown: bool,
    active_category: &str,
) -> String {
    if is_search_results || drilldown {
        "Latest".to_string()
    } else {
        active_category.to_string()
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

/// Drops everything the previous account left on screen and in memory.
///
/// Sign-out and a successful sign-in share this: signing in *without* a prior
/// sign-out (the token-expiry window) must not inherit the previous account's
/// views, paging, filters, caches, capability set or Home shelves. Global
/// settings — saved servers, playback preferences, libraries — are untouched.
///
/// The caller is responsible for bumping the session generation, which is what
/// invalidates work that is still in flight (`AppContext::begin_session` /
/// `end_session` do both).
fn reset_browser_state_for_session_change(
    ui: &MainWindow,
    ctx: &AppContext,
    state: &BrowsingHandlerState,
) {
    state.catalog_views.borrow_mut().clear();
    reset_shared_browser_state(ui, ctx, &state.session_scoped());
}

/// The part of the reset that a worker can request: everything except the view
/// snapshots, which live on the UI thread.
fn reset_shared_browser_state(
    ui: &MainWindow,
    ctx: &AppContext,
    state: &SessionScopedBrowserState,
) {
    *state
        .catalog_paging
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = CatalogPageState::default();
    state
        .catalog_filters
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    state
        .catalog_filter_options
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    let _ = ctx.local_store.remove_setting(CATALOG_FILTERS_SETTING);
    let _ = ctx
        .local_store
        .remove_setting(home::HOME_SHELVES_CACHE_SETTING);
    // Invalidate every request that is still in flight for the old session.
    state.catalog_generation.fetch_add(1, Ordering::SeqCst);
    state
        .search_debounce_generation
        .fetch_add(1, Ordering::SeqCst);
    state
        .performer_search_generation
        .fetch_add(1, Ordering::SeqCst);
    clear_home_categories_cache();

    ctx.catalog
        .cached_catalog
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    ctx.catalog
        .home_catalog
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();

    set_home_shelves(
        ui,
        &[Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new()],
    );
    ui.set_home_category_shelves(Rc::new(slint::VecModel::from(Vec::new())).into());
    set_home_discovery_shelves(ui, Vec::new());
    set_home_category_options(ui, &[], &[]);
    ui.set_catalog_active_filter_count(0);
    sync_catalog_filters_to_ui(ui, &ui.get_active_category(), &CatalogFilters::default());
    ui.set_catalog_extended_filters_available(true);
    set_catalog(ui, Vec::new());
}

pub fn install_stage2_handlers(ui: &MainWindow, ctx: &AppContext) {
    refresh_recent_searches_for_context(ui, &ctx.local_store);

    let state = BrowsingHandlerState::new(&ctx.local_store);
    install_navigation_and_auth_handlers(ui, ctx, &state);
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
                "unwatched" => {
                    let next = !value.unwatched;
                    value.set_unwatched_only(next);
                }
                "watched" => {
                    let next = !value.watched;
                    value.set_watched_only(next);
                }
                "favorites" => value.favorites_only = !value.favorites_only,
                "year" => value.cycle_year(),
                "resolution" => value.cycle_min_height(),
                "recent" => value.cycle_recent_days(),
                "duration-bounds-clear" => {
                    value.min_duration = None;
                    value.max_duration = None;
                }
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

/// Where a query typed on a specialized screen belongs. Those screens filter
/// their own list instead of starting a global multi-source search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ScopedSearch {
    /// A drill-down list searches the flat video list.
    LatestList,
    /// A list screen re-filters itself with the query.
    CurrentList,
    /// Performers has its own search field.
    Performers,
}

/// The screen a query is scoped to, or `None` when the regular catalog search
/// should run.
pub(super) fn scoped_search_target(
    drilldown: bool,
    current_category: &str,
) -> Option<ScopedSearch> {
    if drilldown {
        return Some(ScopedSearch::LatestList);
    }
    if matches!(
        current_category,
        "Studios" | "Categories" | "Favorites" | "Watch History" | "Continue Watching" | "Resume"
    ) {
        return Some(ScopedSearch::CurrentList);
    }
    if current_category == "Performers" {
        return Some(ScopedSearch::Performers);
    }
    None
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
    match scoped_search_target(ui.get_catalog_category_drilldown(), current_category) {
        Some(ScopedSearch::LatestList) => {
            ui.set_search_query(query.into());
            ui.set_search_applied_query(query.into());
            let search_context = active_search_context(ui);
            if !query.is_empty() {
                let _ = local_store.add_search_query_context(&search_context, query);
            }
            refresh_recent_searches_for_context(ui, local_store);
            ui.invoke_filter_category("Latest".into());
            true
        }
        Some(ScopedSearch::CurrentList) => {
            ui.set_search_query(query.into());
            ui.set_search_applied_query(query.into());
            let search_context = active_search_context(ui);
            if !query.is_empty() {
                let _ = local_store.add_search_query_context(&search_context, query);
            }
            refresh_recent_searches_for_context(ui, local_store);
            ui.invoke_filter_category(current_category.into());
            true
        }
        Some(ScopedSearch::Performers) => {
            ui.set_performer_search_query(query.into());
            ui.set_search_applied_query(query.into());
            if !query.is_empty() {
                let _ = local_store.add_search_query_context("performers", query);
            }
            refresh_recent_searches_for_context(ui, local_store);
            ui.invoke_filter_category("Performers".into());
            true
        }
        None => false,
    }
}

fn install_navigation_and_auth_handlers(
    ui: &MainWindow,
    ctx: &AppContext,
    state: &BrowsingHandlerState,
) {
    install_screen_navigation_handlers(ui, ctx);
    install_auth_handlers(ui, ctx, state);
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

#[cfg(test)]
mod scope_tests {
    use super::*;

    #[test]
    fn filter_scope_follows_search_and_drilldown_into_the_video_tab() {
        // A search lists videos whatever tab is behind it.
        assert_eq!(filter_scope_for(true, false, "Studios"), "Latest");
        // A drill-down is still the video list.
        assert_eq!(filter_scope_for(false, true, "Studios"), "Latest");
        assert_eq!(filter_scope_for(false, false, "Studios"), "Studios");
        assert_eq!(filter_scope_for(false, false, "Performers"), "Performers");
    }

    #[test]
    fn scoped_search_target_picks_the_screen_the_query_belongs_to() {
        assert_eq!(
            scoped_search_target(true, "Performers"),
            Some(ScopedSearch::LatestList)
        );
        for category in [
            "Studios",
            "Categories",
            "Favorites",
            "Watch History",
            "Continue Watching",
            "Resume",
        ] {
            assert_eq!(
                scoped_search_target(false, category),
                Some(ScopedSearch::CurrentList),
                "{category}"
            );
        }
        assert_eq!(
            scoped_search_target(false, "Performers"),
            Some(ScopedSearch::Performers)
        );
        // Everything else runs the global search.
        assert_eq!(scoped_search_target(false, "Latest"), None);
        assert_eq!(scoped_search_target(false, "Channels"), None);
    }

    #[test]
    fn catalog_error_maps_401_to_session_expired_and_keeps_other_messages() {
        assert_eq!(CatalogError::Unauthorized.to_string(), "Session expired");
        assert_eq!(CatalogError::Api("HTTP 500".into()).to_string(), "HTTP 500");
        assert!(CatalogError::Unauthorized.is_unauthorized());
        assert!(!CatalogError::Api("HTTP 403".into()).is_unauthorized());
    }

    #[test]
    fn performer_filter_honours_letter_photos_and_query() {
        let mut anna = TvItem::new("anna", "Anna");
        anna.genres = vec!["__adult_hub_performer".into()];
        anna.primary_image_tag = Some("tag".into());
        let mut adam = TvItem::new("adam", "Adam");
        adam.genres = vec!["__adult_hub_performer".into()];
        let unrelated = TvItem::new("movie", "Anna Movie");
        let items = vec![anna, adam, unrelated];

        assert_eq!(filter_performer_results(&items, "", false, "").len(), 2);
        assert_eq!(filter_performer_results(&items, "A", false, "").len(), 2);
        let photo_only = filter_performer_results(&items, "", true, "");
        assert_eq!(photo_only.len(), 1);
        assert_eq!(photo_only[0].id, "anna");
        let searched = filter_performer_results(&items, "", false, "ada");
        assert_eq!(searched.len(), 1);
        assert_eq!(searched[0].id, "adam");
    }
}

#[cfg(test)]
mod tests;
