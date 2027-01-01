//! Catalog page fetching: the Adult Hub catalog/taxonomy queries, search
//! supplements and the empty-page retry. Nav and view state stay in `super`.
use super::*;

use super::items::{CatalogPage, item_matches_query};
use super::state::SearchTypeTotals;

/// The rows whose title is still a raw provider reference, in list order and
/// capped so a long resume list cannot fan out into hundreds of lookups.
pub(super) fn hydration_indices(items: &[TvItem], limit: usize) -> Vec<usize> {
    if limit == 0 {
        return Vec::new();
    }
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| resume_title_needs_hydration(item))
        .map(|(index, _)| index)
        .take(limit)
        .collect()
}

/// Replace raw Telegram references with real catalog metadata.
///
/// Resume and history rows can predate canonical ids: the title is the bare
/// provider reference (`channel:message:file`). Look the material up by its
/// canonical id (adding the `telegram:` prefix when needed) and copy only the
/// metadata fields, so local progress keys stay untouched.
pub(super) fn hydrate_missing_titles(
    client: &AdultHubClient,
    items: &mut [TvItem],
    limit: usize,
    stale: &dyn Fn() -> bool,
) {
    // Every row is one detail request, so a page nobody waits for must not pay
    // for any of them. The check stays here rather than in each spawned task:
    // the lookups run concurrently, so only the batch has a caller left to miss.
    if items.is_empty() || limit == 0 || stale() {
        return;
    }
    let missing_indices = hydration_indices(items, limit);
    if missing_indices.is_empty() {
        return;
    }
    let hydrated = std::thread::scope(|scope| {
        let handles = missing_indices
            .iter()
            .filter_map(|index| {
                let id = items.get(*index)?.id.clone();
                let lookup = catalog_lookup_id(&id);
                Some(scope.spawn(move || {
                    client
                        .get_catalog_video_detail(&lookup)
                        .ok()
                        .map(TvItem::from)
                        .map(|meta| (*index, meta))
                }))
            })
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .filter_map(|handle| handle.join().ok().flatten())
            .collect::<Vec<_>>()
    });
    for (index, meta) in hydrated {
        let Some(entry) = items.get_mut(index) else {
            continue;
        };
        entry.title = meta.title;
        entry.primary_image_tag = meta.primary_image_tag;
        entry.runtime_ticks = entry.runtime_ticks.or(meta.runtime_ticks);
        entry.source_provider = meta.source_provider;
    }
}

/// Which facets a catalog page carries. The favorites shortcut is only safe
/// while none of them is set.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct CatalogPageFacets {
    pub(super) query: bool,
    pub(super) category: bool,
    pub(super) studio: bool,
    pub(super) performer: bool,
    pub(super) sort: u8,
    pub(super) duration: u8,
    pub(super) unwatched: bool,
    /// 0.8.0 filters the favourites endpoint does not understand at all.
    pub(super) watched: bool,
    pub(super) year: bool,
    pub(super) min_height: bool,
    pub(super) recent_days: bool,
    pub(super) duration_bounds: bool,
}

/// The Favorites tab can be served by the favourites endpoint only while no
/// facet the videos query alone understands is active: those are applied by the
/// videos query below, so taking the shortcut would silently ignore them.
pub(super) fn favorites_fast_path(category: &str, facets: &CatalogPageFacets) -> bool {
    category == "Favorites"
        && !facets.query
        && !facets.category
        && !facets.studio
        && !facets.performer
        && facets.sort == 0
        && facets.duration == 0
        && !facets.unwatched
        && !facets.watched
        && !facets.year
        && !facets.min_height
        && !facets.recent_days
        && !facets.duration_bounds
}

/// The facets the server understands. The duration bucket and "unwatched" are
/// deliberately absent: they stay a local filter on top of the page.
pub(super) struct VideosQueryFacets<'a> {
    pub(super) sort: &'a str,
    pub(super) direction: &'a str,
    pub(super) q: Option<&'a str>,
    pub(super) category: Option<&'a str>,
    pub(super) studio: Option<&'a str>,
    pub(super) performer: Option<&'a str>,
    pub(super) favorite: bool,
    pub(super) quality: Option<&'a str>,
    /// Extended 0.8.0 filters, already reduced to "selected or not".
    pub(super) watched_only: Option<bool>,
    pub(super) unwatched_only: Option<bool>,
    pub(super) year: Option<i32>,
    pub(super) min_height: Option<u32>,
    pub(super) recent_days: Option<u32>,
    pub(super) min_duration: Option<u64>,
    pub(super) max_duration: Option<u64>,
}

/// One catalog page request for the videos endpoint.
pub(super) fn build_videos_query<'a>(
    offset: usize,
    facets: &'a VideosQueryFacets<'a>,
) -> adult_hub_client::CatalogVideosQuery<'a> {
    adult_hub_client::CatalogVideosQuery {
        offset: Some(offset as u64),
        limit: Some(CATALOG_PAGE_SIZE as u64),
        sort: Some(facets.sort),
        direction: Some(facets.direction),
        channel_id: None,
        q: facets.q,
        category: facets.category,
        tag: None,
        studio: facets.studio,
        performer: facets.performer,
        performer_id: None,
        min_duration: facets.min_duration,
        max_duration: facets.max_duration,
        is_favorite: facets.favorite.then_some(true),
        quality: facets.quality,
        watched_only: facets.watched_only,
        unwatched_only: facets.unwatched_only,
        year: facets.year,
        min_height: facets.min_height,
        recent_days: facets.recent_days,
        seed: None,
        refresh: false,
    }
}

/// Rows asked for per request while gathering watch history. The catalog
/// videos endpoint validates `limit` as `1..=100` and rejects larger pages
/// with HTTP 422, so history paging walks forward in chunks of at most 100.
pub(super) const HISTORY_FETCH_LIMIT: u64 = 100;

/// Most rows a locally ordered history list gathers. Ordering watched rows by
/// title or runtime has no server counterpart, so every row has to be seen
/// before the list can be cut; this is where a very long history stops costing
/// more requests. Rows are gathered in the requested order, so the tail the
/// bound drops is the least relevant part of the history.
pub(super) const HISTORY_GATHER_MAX_ROWS: usize = 2_000;

/// Next offset of the history gather walk, or `None` once it is complete. A
/// superseded list is complete for paging purposes: the answer is dropped, so
/// no further range is worth a request. Pure so the paging arithmetic (forward
/// only, bounded, stops on the last page) is testable without a server.
pub(super) fn plan_history_gather(
    collected: usize,
    has_more: bool,
    superseded: bool,
) -> Option<u64> {
    (has_more && !superseded && collected < HISTORY_GATHER_MAX_ROWS).then_some(collected as u64)
}

/// One catalog videos request for the Watch History tab.
///
/// Kept pure so unit tests verify the request shape (`limit <= 100`,
/// `sort = last_watched`, explicit `direction`) without a server.
pub(super) fn build_history_query(
    offset: u64,
    gather: bool,
    descending: bool,
) -> adult_hub_client::CatalogVideosQuery<'static> {
    let limit = if gather {
        HISTORY_FETCH_LIMIT
    } else {
        CATALOG_PAGE_SIZE as u64
    };
    adult_hub_client::CatalogVideosQuery {
        offset: Some(offset),
        limit: Some(limit),
        sort: Some("last_watched"),
        // The server pins `last_watched` to newest first unless it is told
        // otherwise, which made an ascending history render identical to a
        // descending one.
        direction: Some(if descending { "desc" } else { "asc" }),
        ..Default::default()
    }
}

/// Whether a history list has to be ordered here rather than by the server.
///
/// The videos endpoint takes one sort key, so `last_watched` cannot also be
/// ordered by title or runtime.
pub(super) fn history_is_locally_sorted(sort: u8) -> bool {
    matches!(sort, 1 | 2)
}

/// Order a watch-history list by the chip the user picked.
///
/// Reversing an ascending list instead of choosing the direction would flip the
/// ties as well, so every rule is spelled out here: the direction applies to
/// the picked key, a row that cannot answer it is kept last in both directions
/// (the endpoint orders `duration` with `NULLS LAST`, it does not treat an
/// unknown runtime as zero) and every tie falls back to the row id ascending,
/// which makes the same rows page identically on every request.
pub(super) fn sort_watch_history(items: &mut [TvItem], sort: u8, descending: bool) {
    let by_key = |order: std::cmp::Ordering| {
        if descending { order.reverse() } else { order }
    };
    match sort {
        1 => items.sort_by(|a, b| {
            by_key(a.title.to_lowercase().cmp(&b.title.to_lowercase()))
                .then_with(|| a.id.cmp(&b.id))
        }),
        2 => items.sort_by(|a, b| match (a.runtime_ticks, b.runtime_ticks) {
            (None, None) => a.id.cmp(&b.id),
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (Some(_), None) => std::cmp::Ordering::Less,
            (Some(left), Some(right)) => by_key(left.cmp(&right)).then_with(|| a.id.cmp(&b.id)),
        }),
        // "Last watched" keeps the server order: the timestamp itself is not
        // part of a catalog row, so re-ordering it here could only guess.
        _ => {}
    }
}

/// Order the rows of the local watch-history table for the offline list.
///
/// Storage keeps them newest first and a stored row carries no runtime the
/// client could re-key on, so an ascending "last watched" is that order
/// reversed; the title and duration chips are ordered by [`sort_watch_history`]
/// instead, which reads the direction itself.
pub(super) fn order_local_watch_history(
    mut rows: Vec<TvItem>,
    sort: u8,
    descending: bool,
) -> Vec<TvItem> {
    if sort == 0 && !descending {
        rows.reverse();
    }
    sort_watch_history(&mut rows, sort, descending);
    rows
}

/// Cut one page out of a fully ordered, already filtered history list.
pub(super) fn page_watch_history(rows: Vec<TvItem>, start_index: usize) -> CatalogPage {
    let total_count = rows.len();
    let items = rows
        .into_iter()
        .skip(start_index)
        .take(CATALOG_PAGE_SIZE)
        .collect::<Vec<_>>();
    let next_start = start_index + items.len();
    CatalogPage {
        items,
        next_start,
        total_count,
        has_more: next_start < total_count,
        supplemental_total: 0,
        random_seed: None,
    }
}

fn get_adult_hub_catalog_page(
    session: &Session,
    local_store: &LocalStore,
    category: &str,
    query: &str,
    start_index: usize,
    filters: CatalogFilters,
    random_seed: Option<&str>,
    stale: &dyn Fn() -> bool,
) -> std::result::Result<CatalogPage, CatalogError> {
    let client = adult_hub_client::AdultHubClient::new(&session.server_url)
        .map_err(|e| CatalogError::Api(format!("Failed to initialize Adult Hub client: {e}")))?
        .with_token(&session.access_token);

    if category == "Watch History" {
        let query = query.trim().to_lowercase();
        let gather = history_is_locally_sorted(filters.sort);
        let history_request = |offset| build_history_query(offset, gather, filters.descending);
        // A gathered list starts at the first watched row; a server-ordered one
        // starts at the row the visible list stopped at.
        let first_offset = if gather { 0 } else { start_index as u64 };
        let mut page = match client.get_catalog_videos(&history_request(first_offset)) {
            Ok(first) if gather => {
                let mut rows = first
                    .items
                    .into_iter()
                    .map(TvItem::from)
                    .collect::<Vec<_>>();
                let mut has_more = first.has_more;
                // The gather can walk twenty ranges; a locally sorted list the
                // user already left stops at the next step instead of finishing
                // the walk for a page that will be dropped.
                while let Some(offset) = plan_history_gather(rows.len(), has_more, stale()) {
                    match client.get_catalog_videos(&history_request(offset)) {
                        Ok(more) => {
                            let added = more.items.len();
                            has_more = more.has_more;
                            rows.extend(more.items.into_iter().map(TvItem::from));
                            // A page that answers no row would restart the walk
                            // at the same offset; stopping keeps the list short
                            // instead of looping over it forever.
                            if added == 0 {
                                break;
                            }
                        }
                        // A failed range keeps what was gathered so far rather
                        // than emptying the tab.
                        Err(_) => break,
                    }
                }
                let mut history = rows
                    .into_iter()
                    .filter(|item| item_matches_query(item, &query) && filters.accepts(item))
                    .collect::<Vec<_>>();
                sort_watch_history(&mut history, filters.sort, filters.descending);
                page_watch_history(history, start_index)
            }
            // "Last watched" is already the order the user asked for, so the
            // window can come straight from the server: no history walk and no
            // cap on how far back the list goes.
            Ok(first) => {
                let server_rows = first.items.len();
                let items = first
                    .items
                    .into_iter()
                    .map(TvItem::from)
                    .filter(|item| item_matches_query(item, &query) && filters.accepts(item))
                    .collect::<Vec<_>>();
                CatalogPage {
                    items,
                    next_start: start_index + server_rows,
                    total_count: first.total_count as usize,
                    has_more: first.has_more && server_rows > 0,
                    supplemental_total: 0,
                    random_seed: None,
                }
            }
            Err(_) => {
                // Offline, or a server without `last_watched`. The local table
                // keeps the newest 100 rows per account by design, so this asks
                // for everything it holds rather than a page of it.
                let rows = local_store
                    .get_watch_history(HISTORY_GATHER_MAX_ROWS)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|json| serde_json::from_str::<TvItem>(&json).ok())
                    .collect::<Vec<_>>();
                let history = order_local_watch_history(rows, filters.sort, filters.descending)
                    .into_iter()
                    .filter(|item| item_matches_query(item, &query) && filters.accepts(item))
                    .collect::<Vec<_>>();
                page_watch_history(history, start_index)
            }
        };
        hydrate_missing_titles(&client, &mut page.items, 20, stale);
        page.items.retain(|item| !has_unresolved_raw_title(item));
        return Ok(page);
    }

    if category == "Categories" {
        let q_term = (!query.trim().is_empty()).then(|| query.trim());
        let cat_resp = client
            .get_categories(&adult_hub_client::CatalogTaxonomyQuery {
                offset: Some(start_index as u64),
                limit: Some(CATALOG_PAGE_SIZE as u64),
                q: q_term,
            })
            .map_err(CatalogError::from)?;

        let total_count = cat_resp.total_count as usize;
        let has_more = cat_resp.has_more();
        let items: Vec<TvItem> = cat_resp
            .items
            .into_iter()
            .map(|item| item.to_category_tv_item())
            .collect();
        let next_start = start_index + items.len();

        return Ok(CatalogPage {
            items,
            next_start,
            total_count,
            has_more,
            supplemental_total: 0,
            random_seed: None,
        });
    }

    if category == "Studios" {
        let q_term = (!query.trim().is_empty()).then(|| query.trim());
        let studio_resp = client
            .get_studios(&adult_hub_client::CatalogTaxonomyQuery {
                offset: Some(start_index as u64),
                limit: Some(CATALOG_PAGE_SIZE as u64),
                q: q_term,
            })
            .map_err(CatalogError::from)?;

        let total_count = studio_resp.total_count as usize;
        let has_more = studio_resp.has_more();
        let items: Vec<TvItem> = studio_resp
            .items
            .into_iter()
            .map(|item| item.to_studio_tv_item())
            .collect();
        let next_start = start_index + items.len();

        return Ok(CatalogPage {
            items,
            next_start,
            total_count,
            has_more,
            supplemental_total: 0,
            random_seed: None,
        });
    }

    if category == "Performers" {
        let q_term = (!query.trim().is_empty()).then(|| query.trim());
        let letter_term =
            (!filters.performer_letter.trim().is_empty()).then(|| filters.performer_letter.trim());
        let (performer_sort, performer_direction) = filters.performer_sort.query();
        let perf_resp = client
            .get_performers(&adult_hub_client::CatalogPerformersQuery {
                offset: Some(start_index as u64),
                limit: Some(CATALOG_PAGE_SIZE as u64),
                q: q_term,
                letter: letter_term,
                photo_only: filters.performer_photo_only.then_some(true),
                sort: Some(performer_sort),
                direction: Some(performer_direction),
            })
            .map_err(CatalogError::from)?;

        let total_count = perf_resp.total_count as usize;
        let has_more = perf_resp.has_more();
        let items: Vec<TvItem> = perf_resp.items.into_iter().map(TvItem::from).collect();
        let next_start = start_index + items.len();

        return Ok(CatalogPage {
            items,
            next_start,
            total_count,
            has_more,
            supplemental_total: 0,
            random_seed: None,
        });
    }

    if category == "Random" {
        // The snapshot the grid filters with, handed to the walk so a slice whose
        // rows are all excluded refills instead of arriving as a short page.
        let excluded = CatalogFilterSet::from_store(local_store);
        return random_catalog_page(
            &client,
            &filters,
            Some(&excluded),
            start_index,
            random_seed,
            stale,
        );
    }

    let sort_str = match filters.sort {
        1 => "title",
        2 => "duration",
        _ => "latest",
    };
    let direction_str = if filters.descending { "desc" } else { "asc" };

    let q_term = (!query.trim().is_empty()).then(|| query.trim());
    let category_filter = (!filters.genre.is_empty()).then_some(filters.genre.as_str());
    let studio_filter = (!filters.studio.is_empty()).then_some(filters.studio.as_str());
    let performer_filter = (!filters.performer.is_empty()).then_some(filters.performer.as_str());

    let is_favorites_category = category == "Favorites";
    let is_fav_filter = is_favorites_category || filters.favorites_only;

    let facets = CatalogPageFacets {
        query: q_term.is_some(),
        category: category_filter.is_some(),
        studio: studio_filter.is_some(),
        performer: performer_filter.is_some(),
        sort: filters.sort,
        duration: filters.duration,
        unwatched: filters.unwatched,
        watched: filters.watched,
        year: filters.year.is_some(),
        min_height: filters.min_height.is_some(),
        recent_days: filters.recent_days.is_some(),
        duration_bounds: filters.min_duration.is_some() || filters.max_duration.is_some(),
    };

    if favorites_fast_path(category, &facets) {
        let fav_resp = client
            .get_favorites(
                Some(start_index as u64),
                Some(CATALOG_PAGE_SIZE as u64),
                Some(sort_str),
                Some(direction_str),
            )
            .map_err(CatalogError::from)?;

        let total_count = fav_resp.total_count as usize;
        let has_more = fav_resp.has_more();
        let items: Vec<TvItem> = fav_resp.items.into_iter().map(TvItem::from).collect();
        let next_start = start_index + items.len();

        return Ok(CatalogPage {
            items,
            next_start,
            total_count,
            has_more,
            supplemental_total: 0,
            random_seed: None,
        });
    }

    let query_facets = VideosQueryFacets {
        sort: sort_str,
        direction: direction_str,
        q: q_term,
        category: category_filter,
        studio: studio_filter,
        performer: performer_filter,
        favorite: is_fav_filter,
        quality: filters.quality.query(),
        // The two watch-state flags are mutually exclusive; sending both would
        // ask the server for "watched and unwatched" at once.
        watched_only: filters.watched.then_some(true),
        unwatched_only: filters.unwatched.then_some(true),
        year: filters.year,
        min_height: filters.min_height,
        recent_days: filters.recent_days,
        min_duration: filters.min_duration,
        max_duration: filters.max_duration,
    };
    let build_request = |offset: usize| build_videos_query(offset, &query_facets);

    let resp = client
        .get_videos(&build_request(start_index))
        .map_err(CatalogError::from)?;

    let total_count = resp.total_count as usize;
    let mut has_more = resp.has_more;
    let mut next_start = start_index + resp.items.len();
    let mut items =
        apply_local_filters(resp.items.into_iter().map(TvItem::from).collect(), &filters);

    // The local facets can leave a page short while the server still has rows.
    // Walk forward range by range instead of returning a half-empty grid;
    // `next_start` always points at the first row this page did not fetch.
    // The follow-up ranges only replace rows the local filters dropped, so a tab
    // the user already left asks for no further range.
    let mut attempts = 0;
    loop {
        match plan_page_fill(
            items.len(),
            CATALOG_PAGE_SIZE,
            has_more,
            next_start,
            attempts,
            stale(),
        ) {
            PageFillStep::Done => break,
            PageFillStep::Fetch { offset } => {
                attempts += 1;
                let more = client
                    .get_videos(&build_request(offset))
                    .map_err(CatalogError::from)?;
                let server_count = more.items.len();
                has_more = more.has_more && server_count > 0;
                next_start = offset + server_count;
                items.extend(apply_local_filters(
                    more.items.into_iter().map(TvItem::from).collect(),
                    &filters,
                ));
            }
        }
    }

    Ok(CatalogPage {
        items,
        next_start,
        total_count,
        has_more,
        supplemental_total: 0,
        random_seed: None,
    })
}

/// How many follow-up ranges one page may request to replace rows the local
/// filters dropped.
pub(super) const CATALOG_FILL_ATTEMPTS: usize = 3;

/// One decision of the page-fill loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PageFillStep {
    /// The page is full enough, the server has no more rows, the budget is
    /// spent, or nobody waits for the page any more.
    Done,
    /// Ask the server for the range starting at the first row not fetched yet.
    Fetch { offset: usize },
}

/// Decide whether a locally filtered page needs another server range. Pure, so
/// the paging arithmetic (forward only, bounded) is testable without a server.
pub(super) fn plan_page_fill(
    filtered_len: usize,
    page_size: usize,
    server_has_more: bool,
    next_start: usize,
    attempts: usize,
    superseded: bool,
) -> PageFillStep {
    if superseded
        || filtered_len >= page_size
        || !server_has_more
        || attempts >= CATALOG_FILL_ATTEMPTS
    {
        PageFillStep::Done
    } else {
        PageFillStep::Fetch { offset: next_start }
    }
}

/// The facets the server has no parameter for: the duration bucket and
/// `unwatched`. Unknown runtimes stay visible; see
/// [`CatalogFilters::duration_accepts`].
pub(super) fn apply_local_filters(items: Vec<TvItem>, filters: &CatalogFilters) -> Vec<TvItem> {
    if filters.duration == 0 && !filters.unwatched {
        return items;
    }
    items
        .into_iter()
        .filter(|item| filters.duration_accepts(item) && filters.watched_accepts(item))
        .collect()
}

/// Random tab pages sample the catalog instead of walking it in order.
///
/// Each call asks the server for a page at a random offset, applies the same
/// local filters as the other video tabs, then shuffles the page. `next_start`
/// is therefore a page counter, not a server offset.
fn get_catalog_page(
    session: &Session,
    local_store: &LocalStore,
    category: &str,
    query: &str,
    start_index: usize,
    filters: CatalogFilters,
    random_seed: Option<&str>,
    stale: &dyn Fn() -> bool,
) -> std::result::Result<CatalogPage, CatalogError> {
    // Every tab branch of the real fetch opens with a catalog request, so the
    // check belongs here: a worker whose page the UI already replaced answers an
    // empty page whose `next_start` does not move, and no connection is made.
    // `apply_category_page` and the load-more callback re-check the generation
    // and drop the same answer, so nothing visible changes.
    if stale() {
        return Ok(CatalogPage {
            items: Vec::new(),
            next_start: start_index,
            total_count: 0,
            has_more: false,
            supplemental_total: 0,
            random_seed: None,
        });
    }
    get_adult_hub_catalog_page(
        session,
        local_store,
        category,
        query,
        start_index,
        filters,
        random_seed,
        stale,
    )
}

pub(super) fn resolver_base_url_for(local_store: &LocalStore, session: &Session) -> String {
    let stored = local_store
        .get_setting("resolver_base_url")
        .ok()
        .flatten()
        .or_else(|| local_store.get_setting("resolver_url").ok().flatten());
    resolver_base_url(stored.as_deref(), &session.server_url)
}

/// The resolver base URL: the stored value while it is set, otherwise the
/// session's server URL. An empty stored value is meaningful - settings clears
/// both keys when the resolver shares the active server's origin - so it must
/// not be used as a (relative) base.
pub(super) fn resolver_base_url(stored: Option<&str>, session_url: &str) -> String {
    stored
        .map(|value| value.trim().trim_end_matches('/').to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| session_url.to_string())
}

#[derive(Default)]
pub(super) struct SearchSupplements {
    pub(super) people: Option<TvItemsPage>,
    pub(super) studios: Option<TvItemsPage>,
    pub(super) tags: Option<TvItemsPage>,
    pub(super) channels: Option<Vec<TvItem>>,
}

impl SearchSupplements {
    /// Match totals the supplement sources report. Channels arrive in full
    /// from the Resolver (hidden channels are dropped at merge), so the
    /// loaded count *is* the total and stays 0 here for the publish fallback.
    pub(super) fn totals(&self) -> SearchTypeTotals {
        SearchTypeTotals {
            movie: 0,
            performer: self
                .people
                .as_ref()
                .map(|page| page.total_record_count)
                .unwrap_or(0),
            studio: self
                .studios
                .as_ref()
                .map(|page| page.items.len())
                .unwrap_or(0),
            tag: self
                .tags
                .as_ref()
                .map(|page| page.total_record_count)
                .unwrap_or(0),
            channel: 0,
        }
    }
}

pub(super) fn fetch_search_supplements(
    client: &AdultHubClient,
    query: &str,
    stale: &dyn Fn() -> bool,
) -> SearchSupplements {
    let taxonomy_query = CatalogTaxonomyQuery {
        offset: Some(0),
        limit: Some(30),
        q: Some(query),
    };
    // A search the user already replaced has no audience for its taxonomy
    // sections, so all three lists stay unasked.
    if stale() {
        return SearchSupplements {
            people: None,
            studios: None,
            tags: None,
            channels: None,
        };
    }
    std::thread::scope(|scope| {
        let people_task = scope.spawn(|| {
            client
                .get_performers(&adult_hub_client::CatalogPerformersQuery {
                    offset: Some(0),
                    limit: Some(30),
                    q: Some(query),
                    letter: None,
                    photo_only: None,
                    sort: Some("name"),
                    direction: None,
                })
                .map(|response| TvItemsPage {
                    items: response.items.into_iter().map(TvItem::from).collect(),
                    total_record_count: response.total_count as usize,
                    start_index: 0,
                })
                .map_err(|_| {
                    crate::diagnostics::GLOBAL_LOG.w(
                        "Search",
                        "Adult Hub performer search failed; preserving results from other sources",
                    );
                })
                .ok()
        });
        let studio_task = scope.spawn(|| {
            client
                .get_studios(&taxonomy_query)
                .map(|response| TvItemsPage {
                    items: response
                        .items
                        .into_iter()
                        .map(|item| item.to_studio_tv_item())
                        .collect(),
                    total_record_count: response.total_count as usize,
                    start_index: 0,
                })
                .map_err(|_| {
                    crate::diagnostics::GLOBAL_LOG.w(
                        "Search",
                        "Adult Hub studio search failed; preserving results from other sources",
                    );
                })
                .ok()
        });
        let tag_task = scope.spawn(|| {
            client
                .get_categories(&taxonomy_query)
                .map(|response| TvItemsPage {
                    items: response
                        .items
                        .into_iter()
                        .map(|item| item.to_category_tv_item())
                        .collect(),
                    total_record_count: response.total_count as usize,
                    start_index: 0,
                })
                .map_err(|_| {
                    crate::diagnostics::GLOBAL_LOG.w(
                        "Search",
                        "Adult Hub category search failed; preserving results from other sources",
                    );
                })
                .ok()
        });
        SearchSupplements {
            people: people_task.join().ok().flatten(),
            studios: studio_task.join().ok().flatten(),
            tags: tag_task.join().ok().flatten(),
            channels: None,
        }
    })
}

/// Keeps the first row for every id, so a source that repeats a reference
/// cannot grow the grid.
pub(super) fn dedupe_items_by_id(items: &mut Vec<TvItem>) {
    let mut seen = std::collections::HashSet::new();
    items.retain(|item| seen.insert(item.id.clone()));
}

/// Channels are keyed by `<channel>:<message>:<file>`; a hidden channel drops
/// every one of its videos before they reach the grid.
pub(super) fn channel_is_hidden(provider_video_id: Option<&str>, hidden: &[String]) -> bool {
    provider_video_id.is_some_and(|id| {
        id.split(':').next().is_some_and(|channel| {
            hidden
                .iter()
                .any(|hidden_channel| channel.eq_ignore_ascii_case(hidden_channel))
        })
    })
}

/// Appends marked performer/studio/tag/channel items after the movie page,
/// mirroring the ordering and hidden-channel rules the combined search used
/// before the two-stage split. Returns the number of items appended.
pub(super) fn merge_search_supplements(
    movie_page: &mut TvItemsPage,
    supplements: SearchSupplements,
    local_store: &LocalStore,
) -> usize {
    let mut added = 0;
    if let Some(mut people_page) = supplements.people {
        let people_count = people_page.items.len();
        added += people_count;
        for person in &mut people_page.items {
            person.genres.push("__adult_hub_performer".into());
        }
        movie_page.items.extend(people_page.items);
        movie_page.total_record_count += people_count;
    }
    if let Some(mut studio_page) = supplements.studios {
        studio_page.items = crate::catalog::aggregate_studio_items(studio_page.items);
        let studio_count = studio_page.items.len();
        added += studio_count;
        for studio in &mut studio_page.items {
            studio.genres.push("__adult_hub_studio".into());
        }
        movie_page.items.extend(studio_page.items);
        movie_page.total_record_count += studio_count;
    }
    if let Some(mut tag_page) = supplements.tags {
        let tag_count = tag_page.items.len();
        added += tag_count;
        for tag in &mut tag_page.items {
            tag.genres.push("__adult_hub_genre".into());
        }
        movie_page.items.extend(tag_page.items);
        movie_page.total_record_count += tag_count;
    }
    if let Some(channel_items) = supplements.channels {
        let mut channel_items = channel_items;
        dedupe_items_by_id(&mut channel_items);
        let hidden_channels = local_store.get_hidden_channels().unwrap_or_default();
        channel_items
            .retain(|item| !channel_is_hidden(item.provider_video_id.as_deref(), &hidden_channels));
        let channel_count = channel_items.len();
        added += channel_count;
        for channel_item in &mut channel_items {
            channel_item
                .genres
                .push("__adult_hub_channel_search".into());
        }
        movie_page.items.extend(channel_items);
        movie_page.total_record_count += channel_count;
    }
    added
}

/// Stage A of catalog search: the videos-only page without the supplemental
/// fan-out.
pub(super) fn get_search_movies_page_at(
    client: &AdultHubClient,
    query: &str,
    filters: &CatalogFilters,
    start_index: usize,
) -> std::result::Result<CatalogPage, CatalogError> {
    let sort = match filters.sort {
        1 => "title",
        2 => "duration",
        _ => "latest",
    };
    let direction = if filters.descending { "desc" } else { "asc" };
    let response = client
        .get_videos(&adult_hub_client::CatalogVideosQuery {
            offset: Some(start_index as u64),
            limit: Some(CATALOG_PAGE_SIZE as u64),
            sort: Some(sort),
            direction: Some(direction),
            q: Some(query),
            category: (!filters.genre.is_empty()).then_some(filters.genre.as_str()),
            studio: (!filters.studio.is_empty()).then_some(filters.studio.as_str()),
            performer: (!filters.performer.is_empty()).then_some(filters.performer.as_str()),
            is_favorite: filters.favorites_only.then_some(true),
            quality: filters.quality.query(),
            ..Default::default()
        })
        .map_err(|err| {
            if err.is_unauthorized() {
                CatalogError::Unauthorized
            } else {
                CatalogError::Api(err.to_string())
            }
        })?;
    let total_count = response.total_count as usize;
    let server_count = response.items.len();
    let items = response
        .items
        .into_iter()
        .map(TvItem::from)
        .filter(|item| filters.accepts(item))
        .collect::<Vec<_>>();
    let next_start = start_index + server_count;
    Ok(CatalogPage {
        items,
        next_start,
        total_count,
        has_more: response.has_more,
        supplemental_total: 0,
        random_seed: None,
    })
}

pub(super) fn get_catalog_page_with_empty_page_fetch(
    session: &Session,
    local_store: &LocalStore,
    category: &str,
    query: &str,
    start_index: usize,
    filters: CatalogFilters,
    performer_photo_only: bool,
    random_seed: Option<&str>,
    stale: &dyn Fn() -> bool,
) -> std::result::Result<CatalogPage, CatalogError> {
    let mut page = get_catalog_page(
        session,
        local_store,
        category,
        query,
        start_index,
        filters.clone(),
        random_seed,
        stale,
    )?;

    for _ in 0..3 {
        if stale() {
            break;
        }
        let visible = filter_catalog_items(page.items.clone(), local_store);
        let has_visible_items = if category == "Performers" {
            !filter_performer_results(
                &visible,
                filters.performer_letter.as_str(),
                performer_photo_only,
                query,
            )
            .is_empty()
        } else {
            !visible.is_empty()
        };
        if has_visible_items || !page.has_more {
            break;
        }

        let previous_start = page.next_start;
        // The follow-up range stays inside the same shuffle sequence: whatever
        // seed the first page established is reused, so rows cannot repeat.
        let sequence_seed = page
            .random_seed
            .clone()
            .or_else(|| random_seed.map(str::to_string));
        let next_page = get_catalog_page(
            session,
            local_store,
            category,
            query,
            previous_start,
            filters.clone(),
            sequence_seed.as_deref(),
            stale,
        )?;
        if next_page.next_start <= previous_start {
            page.has_more = false;
            break;
        }

        let mut seen = page
            .items
            .iter()
            .map(|item| item.id.clone())
            .collect::<std::collections::HashSet<_>>();
        page.items.extend(
            next_page
                .items
                .into_iter()
                .filter(|item| seen.insert(item.id.clone())),
        );
        page.next_start = next_page.next_start;
        page.has_more = next_page.has_more;
    }

    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(items: Vec<TvItem>, total_record_count: usize) -> TvItemsPage {
        TvItemsPage {
            items,
            total_record_count,
            start_index: 0,
        }
    }

    #[test]
    fn favorites_fast_path_requires_the_favorites_tab_and_no_facets() {
        let facets = CatalogPageFacets::default();
        assert!(favorites_fast_path("Favorites", &facets));
        // Every other tab goes through the videos query, which is the only
        // place that understands the facets.
        assert!(!favorites_fast_path("Latest", &facets));
        assert!(!favorites_fast_path("Watch History", &facets));
    }

    #[test]
    fn favorites_fast_path_refuses_when_a_local_facet_is_active() {
        // The favourites endpoint cannot apply these, so taking it would
        // silently show unfiltered rows.
        let duration = CatalogPageFacets {
            duration: 2,
            ..Default::default()
        };
        assert!(!favorites_fast_path("Favorites", &duration));
        let unwatched = CatalogPageFacets {
            unwatched: true,
            ..Default::default()
        };
        assert!(!favorites_fast_path("Favorites", &unwatched));
    }

    #[test]
    fn favorites_fast_path_refuses_when_a_server_facet_is_set() {
        for facets in [
            CatalogPageFacets {
                query: true,
                ..Default::default()
            },
            CatalogPageFacets {
                category: true,
                ..Default::default()
            },
            CatalogPageFacets {
                studio: true,
                ..Default::default()
            },
            CatalogPageFacets {
                performer: true,
                ..Default::default()
            },
            CatalogPageFacets {
                sort: 1,
                ..Default::default()
            },
        ] {
            assert!(
                !favorites_fast_path("Favorites", &facets),
                "{facets:?} must not use the shortcut"
            );
        }
    }

    #[test]
    fn build_videos_query_maps_every_server_facet() {
        let facets = VideosQueryFacets {
            sort: "duration",
            direction: "desc",
            q: Some("the query"),
            category: Some("category-id"),
            studio: Some("studio-id"),
            performer: Some("performer-id"),
            favorite: true,
            quality: Some("1080p"),
            watched_only: None,
            unwatched_only: Some(true),
            year: Some(2024),
            min_height: Some(1080),
            recent_days: Some(30),
            min_duration: Some(1200),
            max_duration: Some(2400),
        };
        let query = build_videos_query(120, &facets);
        assert_eq!(query.offset, Some(120));
        assert_eq!(query.limit, Some(CATALOG_PAGE_SIZE as u64));
        assert_eq!(query.sort, Some("duration"));
        assert_eq!(query.direction, Some("desc"));
        assert_eq!(query.q, Some("the query"));
        assert_eq!(query.category, Some("category-id"));
        assert_eq!(query.studio, Some("studio-id"));
        assert_eq!(query.performer, Some("performer-id"));
        assert_eq!(query.is_favorite, Some(true));
        assert_eq!(query.quality, Some("1080p"));
        // The duration bucket and "unwatched" stay a local filter, and the
        // channel/tag facets are not part of the catalog page path.
        // The exact server-side bounds are carried; the local duration bucket
        // stays a separate, client-side chip.
        assert_eq!(query.min_duration, Some(1200));
        assert_eq!(query.max_duration, Some(2400));
        assert_eq!(query.watched_only, None);
        assert_eq!(query.unwatched_only, Some(true));
        assert_eq!(query.year, Some(2024));
        assert_eq!(query.min_height, Some(1080));
        assert_eq!(query.recent_days, Some(30));
        assert_eq!(query.channel_id, None);
        assert_eq!(query.tag, None);
        assert_eq!(query.performer_id, None);
    }

    #[test]
    fn build_videos_query_leaves_unset_facets_empty() {
        let facets = VideosQueryFacets {
            sort: "added",
            direction: "desc",
            q: None,
            category: None,
            studio: None,
            performer: None,
            favorite: false,
            quality: None,
            watched_only: None,
            unwatched_only: None,
            year: None,
            min_height: None,
            recent_days: None,
            min_duration: None,
            max_duration: None,
        };
        let query = build_videos_query(0, &facets);
        assert_eq!(query.offset, Some(0));
        assert_eq!(query.q, None);
        assert_eq!(query.category, None);
        assert_eq!(query.studio, None);
        assert_eq!(query.performer, None);
        assert_eq!(query.quality, None);
        assert_eq!(query.is_favorite, None);
        // Nothing the user did not select is sent, so a video without metadata
        // is never excluded by a filter nobody chose.
        assert_eq!(query.watched_only, None);
        assert_eq!(query.unwatched_only, None);
        assert_eq!(query.year, None);
        assert_eq!(query.min_height, None);
        assert_eq!(query.recent_days, None);
        assert_eq!(query.min_duration, None);
        assert_eq!(query.max_duration, None);
        assert_eq!(query.seed, None);
        assert!(!query.refresh);
    }

    #[test]
    fn hydration_only_targets_rows_with_raw_titles_and_respects_the_limit() {
        let items = vec![
            TvItem::new("telegram:room:1:2", "telegram:room:1:2"),
            TvItem::new("resolved", "A real title"),
            TvItem::new("legacy", "room:12:34"),
        ];
        assert_eq!(hydration_indices(&items, 10), vec![0, 2]);
        // The cap keeps a long resume list from fanning out into lookups.
        assert_eq!(hydration_indices(&items, 1), vec![0]);
        assert!(hydration_indices(&items, 0).is_empty());
        assert!(hydration_indices(&[], 5).is_empty());
    }

    #[test]
    fn resolver_base_url_prefers_the_stored_value_and_falls_back_to_the_session() {
        assert_eq!(
            resolver_base_url(Some("https://resolver.example/"), "https://hub.example"),
            "https://resolver.example"
        );
        // Settings clears the key when the resolver shares the server origin,
        // and the cleared value must not be used as a relative base.
        assert_eq!(
            resolver_base_url(Some("   "), "https://hub.example"),
            "https://hub.example"
        );
        assert_eq!(
            resolver_base_url(None, "https://hub.example"),
            "https://hub.example"
        );
    }

    #[test]
    fn channel_is_hidden_matches_the_channel_prefix_case_insensitively() {
        let hidden = vec!["Blocked".to_string()];
        assert!(channel_is_hidden(Some("blocked:12:34"), &hidden));
        assert!(!channel_is_hidden(Some("allowed:12:34"), &hidden));
        assert!(!channel_is_hidden(None, &hidden));
        // Without a configured hidden list nothing is dropped.
        assert!(!channel_is_hidden(Some("blocked:12:34"), &[]));
    }

    #[test]
    fn dedupe_items_by_id_keeps_the_first_row_of_each_id() {
        let mut items = vec![
            TvItem::new("a", "First A"),
            TvItem::new("b", "Only B"),
            TvItem::new("a", "Second A"),
        ];
        dedupe_items_by_id(&mut items);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "First A");
        assert_eq!(items[1].title, "Only B");
    }

    #[test]
    fn supplement_totals_use_server_counts_and_leave_channels_to_the_merge() {
        let supplements = SearchSupplements {
            people: Some(page(vec![TvItem::new("p", "Performer")], 12)),
            // Studios report loaded rows only, so their server total is not used.
            studios: Some(page(
                vec![TvItem::new("s1", "Studio 1"), TvItem::new("s2", "Studio 2")],
                99,
            )),
            tags: Some(page(vec![TvItem::new("t", "Tag")], 7)),
            channels: Some(vec![TvItem::new("c", "Channel")]),
        };
        let totals = supplements.totals();
        assert_eq!(totals.performer, 12);
        assert_eq!(totals.studio, 2);
        assert_eq!(totals.tag, 7);
        assert_eq!(totals.movie, 0);
        assert_eq!(totals.channel, 0);

        let empty = SearchSupplements::default().totals();
        assert_eq!(empty.movie, 0);
        assert_eq!(empty.performer, 0);
        assert_eq!(empty.studio, 0);
        assert_eq!(empty.tag, 0);
        assert_eq!(empty.channel, 0);
    }
}
