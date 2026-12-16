//! Item helpers: query matching, resume ids, legacy ids and page totals.
use super::*;

/// Filters that actually drive the visible list. Search results are always
/// video lists, so they use the "Latest" filter set — the same set the badge
/// and the chips show. Outside search, each category owns its filters. Keeping
/// one scope for display and application is what makes query, filters, the
/// active-filter counter and the rendered results describe one state.
/// Continue Watching duplicated the local Watch History list, so saved or
/// restored navigation entries for it land on History instead of a dead view.
pub(super) fn legacy_catalog_category(category: &str) -> &str {
    match category {
        "Continue Watching" | "Resume" => "Watch History",
        other => other,
    }
}

pub(super) struct CatalogPage {
    pub(super) items: Vec<TvItem>,
    pub(super) next_start: usize,
    pub(super) total_count: usize,
    pub(super) has_more: bool,
    pub(super) supplemental_total: usize,
    /// Shuffle sequence this page belongs to, when it is a random page. `None`
    /// for every other list and for servers that do not seed their shuffle.
    pub(super) random_seed: Option<String>,
}

pub(super) fn reported_catalog_total(
    is_search: bool,
    is_studios: bool,
    query: &str,
    has_more: bool,
    page_total: usize,
    cards_len: usize,
) -> i32 {
    let is_studio_search = is_studios && !query.trim().is_empty();
    if !is_search && is_studio_search {
        // Studio search totals count raw server rows before client-side
        // aggregation, and stay stable through the final page.
        page_total as i32
    } else if !is_search && (is_studios || !has_more) {
        cards_len as i32
    } else {
        page_total as i32
    }
}

/// Matches a catalog item against a lowercased, trimmed search query.
///
/// Titles, ids and overviews are matched by substring. A `telegram:` prefix is
/// ignored for id matching so a pasted Telegram reference still finds its item.
/// Older releases keyed some Telegram items by an opaque hash
/// (`telegram:<hash>`) instead of the canonical provider reference. Those rows
/// are still candidates for a title-based remap, but are never valid API ids.
pub(super) fn is_legacy_telegram_hash_id(id: &str) -> bool {
    id.strip_prefix("telegram:")
        .is_some_and(|rest| !rest.contains(':'))
}

/// Playback id for one entry of the local resume ("Continue watching") shelf.
///
/// Telegram rows are keyed by the provider reference, but older builds stored the
/// catalog id (`telegram:<ref>`) inside the row, and rows written from a catalog
/// item nested the prefix again. Prefixing such a value unconditionally produced
/// `telegram:telegram:…` - an id the catalog and the resolver both reject - so the
/// card opened a 404. Hub rows keep their own catalog id instead of a fake prefix.
pub(super) fn resume_item_id(video_id: &str) -> Option<String> {
    let raw = video_id.trim();
    if raw.is_empty() {
        return None;
    }
    if let Some(full_id) = crate::phash::canonical_telegram_id(raw) {
        return Some(full_id);
    }
    if raw.starts_with("telegram:") {
        // Legacy opaque hash rows are remapped by title further down the shelf.
        let bare = adult_hub_storage::normalize_telegram_provider_id(raw);
        return Some(format!("telegram:{bare}"));
    }
    Some(raw.to_string())
}

pub(super) fn item_matches_query(item: &TvItem, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let stripped = query.strip_prefix("telegram:").unwrap_or(query).trim();
    item.title.to_lowercase().contains(query)
        || item.id.to_lowercase().contains(query)
        || item
            .provider_video_id
            .as_deref()
            .is_some_and(|provider_id| {
                let provider_id = provider_id.to_lowercase();
                provider_id.contains(query)
                    || (!stripped.is_empty() && provider_id.contains(stripped))
            })
        || item
            .overview
            .as_deref()
            .is_some_and(|overview| overview.to_lowercase().contains(query))
}

/// Synthesize a fallback `TvItem` for built-in sample or Telegram IDs when absent from cache.
pub(crate) fn synthesize_item_from_id(id: &str) -> Option<TvItem> {
    if id == "sample" {
        Some(sample_catalog_tv_items()[0].clone())
    } else {
        id.strip_prefix("telegram:").map(|prov_id| TvItem {
            id: id.to_string(),
            title: format!("Telegram video {prov_id}"),
            genres: vec!["Telegram".into()],
            provider_video_id: Some(prov_id.to_string()),
            source_provider: Some("telegram".into()),
            container: Some("mp4".into()),
            ..Default::default()
        })
    }
}
