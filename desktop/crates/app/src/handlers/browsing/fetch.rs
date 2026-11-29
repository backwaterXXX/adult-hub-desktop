//! Catalog page fetching: the Adult Hub catalog/taxonomy queries, search
//! supplements and the empty-page retry. Nav and view state stay in `super`.
use super::*;

use super::items::{CatalogPage, item_matches_query};
use super::state::SearchTypeTotals;

/// Replace raw Telegram references with real catalog metadata.
///
/// Resume and history rows can predate canonical ids: the title is the bare
/// provider reference (`channel:message:file`). Look the material up by its
/// canonical id (adding the `telegram:` prefix when needed) and copy only the
/// metadata fields, so local progress keys stay untouched.
pub(super) fn hydrate_missing_titles(client: &AdultHubClient, items: &mut [TvItem], limit: usize) {
    if items.is_empty() || limit == 0 {
        return;
    }
    let missing_indices = items
        .iter()
        .enumerate()
        .filter(|(_, item)| resume_title_needs_hydration(item))
        .map(|(index, _)| index)
        .take(limit)
        .collect::<Vec<_>>();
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

fn get_adult_hub_catalog_page(
    session: &Session,
    local_store: &LocalStore,
    category: &str,
    query: &str,
    start_index: usize,
    filters: CatalogFilters,
) -> std::result::Result<CatalogPage, CatalogError> {
    let client = adult_hub_client::AdultHubClient::new(&session.server_url)
        .map_err(|e| CatalogError::Api(format!("Failed to initialize Adult Hub client: {e}")))?
        .with_token(&session.access_token);

    if category == "Watch History" {
        let query = query.trim().to_lowercase();
        let mut history = local_store
            .get_watch_history(100)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|json| serde_json::from_str::<TvItem>(&json).ok())
            .filter(|item| item_matches_query(item, &query) && filters.accepts(item))
            .collect::<Vec<_>>();
        if filters.sort == 1 {
            history.sort_by_key(|a| a.title.to_lowercase());
        } else if filters.sort == 2 {
            history.sort_by_key(|item| item.runtime_ticks.unwrap_or(0));
        }
        if !filters.descending && filters.sort != 0 {
            history.reverse();
        }
        let total_count = history.len();
        let mut items = history
            .into_iter()
            .skip(start_index)
            .take(CATALOG_PAGE_SIZE)
            .collect::<Vec<_>>();
        hydrate_missing_titles(&client, &mut items, 20);
        items.retain(|item| !has_unresolved_raw_title(item));
        let next_start = start_index + items.len();
        return Ok(CatalogPage {
            items,
            next_start,
            total_count,
            has_more: next_start < total_count,
            supplemental_total: 0,
        });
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
        });
    }

    if category == "Random" {
        return random_catalog_page(&client, &filters, start_index);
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

    if is_favorites_category
        && q_term.is_none()
        && category_filter.is_none()
        && studio_filter.is_none()
        && performer_filter.is_none()
        && filters.sort == 0
        // The local facets (duration bucket, unwatched) are only applied by the
        // videos query below, so they must not take this shortcut.
        && filters.duration == 0
        && !filters.unwatched
    {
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
        });
    }

    let build_request = |offset: usize| adult_hub_client::CatalogVideosQuery {
        offset: Some(offset as u64),
        limit: Some(CATALOG_PAGE_SIZE as u64),
        sort: Some(sort_str),
        direction: Some(direction_str),
        channel_id: None,
        q: q_term,
        category: category_filter,
        tag: None,
        studio: studio_filter,
        performer: performer_filter,
        performer_id: None,
        min_duration: None,
        is_favorite: is_fav_filter.then_some(true),
        quality: filters.quality.query(),
    };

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
    let mut attempts = 0;
    loop {
        match plan_page_fill(
            items.len(),
            CATALOG_PAGE_SIZE,
            has_more,
            next_start,
            attempts,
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
    })
}

/// How many follow-up ranges one page may request to replace rows the local
/// filters dropped.
pub(super) const CATALOG_FILL_ATTEMPTS: usize = 3;

/// One decision of the page-fill loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PageFillStep {
    /// The page is full enough, the server has no more rows, or the budget is
    /// spent.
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
) -> PageFillStep {
    if filtered_len >= page_size || !server_has_more || attempts >= CATALOG_FILL_ATTEMPTS {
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
) -> std::result::Result<CatalogPage, CatalogError> {
    get_adult_hub_catalog_page(session, local_store, category, query, start_index, filters)
}

pub(super) fn resolver_base_url_for(local_store: &LocalStore, session: &Session) -> String {
    // An empty stored value is meaningful: settings clears both keys when the
    // resolver shares the active server's origin, so it must fall back to the
    // session URL instead of being used as a (relative) base.
    local_store
        .get_setting("resolver_base_url")
        .ok()
        .flatten()
        .or_else(|| local_store.get_setting("resolver_url").ok().flatten())
        .map(|value| value.trim().trim_end_matches('/').to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| session.server_url.clone())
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

pub(super) fn fetch_search_supplements(client: &AdultHubClient, query: &str) -> SearchSupplements {
    let taxonomy_query = CatalogTaxonomyQuery {
        offset: Some(0),
        limit: Some(30),
        q: Some(query),
    };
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
        let mut seen_channel_items = std::collections::HashSet::new();
        channel_items.retain(|item| seen_channel_items.insert(item.id.clone()));
        let hidden_channels = local_store.get_hidden_channels().unwrap_or_default();
        channel_items.retain(|item| {
            !item.provider_video_id.as_ref().is_some_and(|id| {
                id.split(':').next().is_some_and(|channel| {
                    hidden_channels
                        .iter()
                        .any(|hidden| channel.eq_ignore_ascii_case(hidden))
                })
            })
        });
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
        .get_videos(&CatalogVideosQuery {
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
) -> std::result::Result<CatalogPage, CatalogError> {
    let mut page = get_catalog_page(
        session,
        local_store,
        category,
        query,
        start_index,
        filters.clone(),
    )?;

    for _ in 0..3 {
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
        let next_page = get_catalog_page(
            session,
            local_store,
            category,
            query,
            previous_start,
            filters.clone(),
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
