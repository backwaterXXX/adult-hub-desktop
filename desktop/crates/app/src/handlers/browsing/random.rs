//! The Random tab: one deterministic shuffle sequence instead of re-drawing.
//!
//! 0.8.0 shuffles on the server: the first page of a sequence asks for
//! `sort=random` with `refresh=true`, the response echoes the seed it used, and
//! every later page sends that seed back without `refresh`. The result is a
//! stable, non-repeating walk through the whole library — a local shuffle of a
//! random offset could (and did) show the same titles twice.
//!
//! A 0.7.x server ignores both parameters and answers without a seed. That is
//! detected from the response, never assumed, and the tab keeps working through
//! the previous offset-draw path.

use super::items::CatalogPage;
use super::{CATALOG_PAGE_SIZE, CatalogError, CatalogFilters};
use adult_hub_client::{AdultHubClient, AdultHubError, CatalogVideosQuery, TvItem};

/// Fetches one page of the random sequence.
///
/// `page_index` counts pages inside the sequence; `seed` is the seed of the
/// sequence this page belongs to, or `None` for the first page of a new one.
pub(super) fn random_catalog_page(
    client: &AdultHubClient,
    filters: &CatalogFilters,
    page_index: usize,
    seed: Option<&str>,
) -> std::result::Result<CatalogPage, CatalogError> {
    let limit = CATALOG_PAGE_SIZE as u64;
    let map_error = map_error;
    let starts_sequence = page_index == 0 || seed.is_none();
    let query = CatalogVideosQuery {
        // A manual reshuffle always restarts at offset 0, even inside the same
        // hour, because `refresh=true` asks for a brand-new seed.
        offset: Some(if starts_sequence {
            0
        } else {
            page_index as u64 * limit
        }),
        limit: Some(limit),
        sort: Some("random"),
        direction: None,
        channel_id: None,
        q: None,
        category: (!filters.genre.is_empty()).then_some(filters.genre.as_str()),
        tag: None,
        studio: (!filters.studio.is_empty()).then_some(filters.studio.as_str()),
        performer: (!filters.performer.is_empty()).then_some(filters.performer.as_str()),
        performer_id: None,
        min_duration: filters.min_duration,
        max_duration: filters.max_duration,
        is_favorite: filters.favorites_only.then_some(true),
        quality: filters.quality.query(),
        watched_only: filters.watched.then_some(true),
        unwatched_only: filters.unwatched.then_some(true),
        year: filters.year,
        min_height: filters.min_height,
        recent_days: filters.recent_days,
        seed: (!starts_sequence).then_some(seed).flatten(),
        refresh: starts_sequence,
    };

    let response = client.get_videos(&query).map_err(map_error)?;
    let Some(sequence_seed) = response.sequence_seed().map(str::to_string) else {
        // No seed in the reply: this server does not shuffle reproducibly, so
        // fall back once instead of pretending the page is part of a sequence.
        return legacy_random_catalog_page(client, filters, page_index);
    };

    let total_count = response.total_count as usize;
    let has_more = response.has_more;
    let items = response
        .items
        .into_iter()
        .map(TvItem::from)
        .filter(|item| filters.accepts(item))
        .collect::<Vec<_>>();

    Ok(CatalogPage {
        items,
        // The next page of this sequence starts after the rows just delivered.
        next_start: page_index + 1,
        total_count,
        has_more,
        supplemental_total: 0,
        random_seed: Some(sequence_seed),
    })
}

fn map_error(err: AdultHubError) -> CatalogError {
    if err.is_unauthorized() {
        CatalogError::Unauthorized
    } else {
        CatalogError::Api(err.to_string())
    }
}

/// The pre-0.8.0 draw: read `total_count`, then sample one random offset.
///
/// Kept only for servers that ignore the seeding parameters. It draws a fresh
/// offset per page and shuffles locally, which is why it is a fallback and not
/// the default: two draws can repeat the same rows.
fn legacy_random_catalog_page(
    client: &AdultHubClient,
    filters: &CatalogFilters,
    page_index: usize,
) -> std::result::Result<CatalogPage, CatalogError> {
    let limit = CATALOG_PAGE_SIZE as u64;
    let build_query = |offset: u64| CatalogVideosQuery {
        offset: Some(offset),
        limit: Some(limit),
        // Ordering is discarded; a deterministic server order is required only
        // so pagination has an offset to sample from.
        sort: Some("latest"),
        direction: Some("desc"),
        channel_id: None,
        q: None,
        category: (!filters.genre.is_empty()).then_some(filters.genre.as_str()),
        tag: None,
        studio: (!filters.studio.is_empty()).then_some(filters.studio.as_str()),
        performer: (!filters.performer.is_empty()).then_some(filters.performer.as_str()),
        performer_id: None,
        min_duration: filters.min_duration,
        max_duration: filters.max_duration,
        is_favorite: filters.favorites_only.then_some(true),
        quality: filters.quality.query(),
        watched_only: filters.watched.then_some(true),
        unwatched_only: filters.unwatched.then_some(true),
        year: filters.year,
        min_height: filters.min_height,
        recent_days: filters.recent_days,
        seed: None,
        refresh: false,
    };

    let probe = client.get_videos(&build_query(0)).map_err(map_error)?;
    let total_count = probe.total_count as usize;
    let offset = random_page_offset(total_count, CATALOG_PAGE_SIZE);
    let response = if offset == 0 {
        probe
    } else {
        client.get_videos(&build_query(offset)).map_err(map_error)?
    };

    let mut items = response
        .items
        .into_iter()
        .map(TvItem::from)
        .filter(|item| filters.accepts(item))
        .collect::<Vec<_>>();
    fastrand::shuffle(&mut items);

    let next_page = page_index + 1;
    // An empty page after the caller's retries means the active filters found
    // nothing in three random slices; stop rather than offer endless retries.
    let has_more =
        !items.is_empty() && random_page_has_more(next_page, total_count, CATALOG_PAGE_SIZE);
    Ok(CatalogPage {
        items,
        next_start: next_page,
        total_count,
        has_more,
        supplemental_total: 0,
        // This draw is not part of a reproducible sequence.
        random_seed: None,
    })
}

/// Largest offset the server can satisfy with one full random page.
pub(super) fn random_page_offset(total_count: usize, limit: usize) -> u64 {
    let max_offset = total_count.saturating_sub(limit);
    if max_offset == 0 {
        0
    } else {
        fastrand::u64(0..=max_offset as u64)
    }
}

pub(super) fn random_page_has_more(next_page: usize, total_count: usize, limit: usize) -> bool {
    let pages = total_count.div_ceil(limit.max(1)).max(1);
    next_page < pages
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_page_can_be_followed_on_the_last_page_it_cannot() {
        assert!(random_page_has_more(1, 120, 50));
        assert!(random_page_has_more(2, 120, 50));
        assert!(!random_page_has_more(3, 120, 50));
        // An empty library never reports another page.
        assert!(!random_page_has_more(1, 0, 50));
    }

    #[test]
    fn the_legacy_draw_stays_inside_the_catalog() {
        for total in [0usize, 1, 49, 50, 51, 250] {
            let offset = random_page_offset(total, 50);
            assert!(offset <= total.saturating_sub(50) as u64, "total {total}");
        }
        assert_eq!(random_page_offset(0, 50), 0);
        assert_eq!(random_page_offset(50, 50), 0);
    }
}
