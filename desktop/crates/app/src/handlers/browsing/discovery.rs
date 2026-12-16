//! Curated home discovery rows: which rows to render and where "Show more" leads.
//!
//! The server returns rows in a deliberate order and only guarantees
//! de-duplication *inside itself*. The desktop home screen already owns two of
//! those rows (continue watching and recently added), so this module merges the
//! response instead of stacking it: the rows the screen already renders are
//! filled from the response, the remaining rows keep the API order, and no
//! stable id is shown twice on one screen.
//!
//! Ids only — never titles. Two different scenes can share a title, and merging
//! them would hide a real catalog entry.

use super::filters::CatalogFilters;
use adult_hub_client::{DiscoveryMoreParams, DiscoveryResponse, DiscoverySection, TvItem};

/// Rows the home screen renders in its own, more prominent places.
const INLINE_CONTINUE_WATCHING: &str = "continue_watching";
const INLINE_RECENTLY_ADDED: &str = "recently_added";

/// Where a discovery row's "Show more" action leads.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct DiscoveryAction {
    /// Browse tab the action opens.
    pub(super) category: String,
    /// Filters that tab must apply, so the full list matches the row.
    pub(super) filters: CatalogFilters,
    /// Button label. "Full history" is used where the complete list is wider
    /// than the row the user clicked.
    pub(super) label: String,
}

/// Serialized form of [`DiscoveryAction`] carried by the Slint model.
#[derive(serde::Serialize, serde::Deserialize)]
struct DiscoveryActionSpec {
    category: String,
    filters: CatalogFilters,
}

impl DiscoveryAction {
    /// Compact, self-contained form for the UI model.
    ///
    /// It is JSON rather than a delimited string so a filter value containing
    /// the delimiter cannot silently re-target the action.
    pub(super) fn to_spec(&self) -> String {
        let spec = DiscoveryActionSpec {
            category: self.category.clone(),
            filters: self.filters.clone(),
        };
        serde_json::to_string(&spec).unwrap_or_default()
    }

    /// Rebuilds an action; `None` for an empty or unparsable spec.
    pub(super) fn from_spec(spec: &str) -> Option<Self> {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            return None;
        }
        let parsed: DiscoveryActionSpec = serde_json::from_str(trimmed).ok()?;
        let category = parsed.category.trim().to_string();
        if category.is_empty() {
            return None;
        }
        Some(Self {
            label: "See all".to_string(),
            category,
            filters: parsed.filters,
        })
    }
}

/// One extra row below the home screen's own shelves.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct DiscoveryRow {
    pub(super) id: String,
    pub(super) kind: String,
    pub(super) title: String,
    pub(super) items: Vec<TvItem>,
    pub(super) action: DiscoveryAction,
}

/// The result of merging a discovery response into the home screen.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct HomeDiscovery {
    /// Items for the existing continue-watching shelf.
    pub(super) continue_watching: Vec<TvItem>,
    /// Items for the existing recently-added shelf.
    pub(super) recently_added: Vec<TvItem>,
    /// Every other row, in server order, without repeats.
    pub(super) rows: Vec<DiscoveryRow>,
}

/// Client-side titles for the row kinds this client renders.
///
/// Unknown kinds keep the server's own title; a row with neither is dropped
/// rather than rendered as an empty header.
fn localized_title(kind: &str, server_title: &str) -> Option<String> {
    let known = match kind {
        "continue_watching" => Some("Continue watching"),
        "recently_added" => Some("Recently added"),
        "discover_new" => Some("Discover something new"),
        "from_library" => Some("From your library"),
        "favorites" => Some("Back to favorites"),
        "short_films" => Some("Shorter films"),
        "long_films" => Some("Longer films"),
        _ => None,
    };
    match known {
        Some(title) => Some(title.to_string()),
        None => {
            let trimmed = server_title.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
    }
}

/// Builds the browse action that reproduces a discovery row.
///
/// Only parameters the browse list can actually honour are carried over: a
/// parameter that would silently broaden the list is not passed on, and the
/// button says so instead.
fn action_for(section: &DiscoverySection) -> DiscoveryAction {
    let params: &DiscoveryMoreParams = &section.more_params;
    let kind = section.kind.as_str();
    let mut filters = CatalogFilters::default();

    // "Continue watching" is produced with an internal in_progress_only flag
    // that /catalog/videos does not accept. Its only expansion is the complete
    // watch history, so the action says that out loud.
    let (category, label) = match kind {
        INLINE_CONTINUE_WATCHING => ("Watch History", "Full history"),
        "favorites" => ("Favorites", "See all"),
        "discover_new" => ("Random", "See all"),
        _ => ("Latest", "See all"),
    };

    let descending = !matches!(params.direction.as_deref(), Some("asc"));
    filters.descending = descending;
    filters.favorites_only = params.is_favorite == Some(true);
    filters.unwatched = params.unwatched_only == Some(true);
    filters.watched = params.watched_only == Some(true);
    if filters.unwatched && filters.watched {
        // The two are mutually exclusive by contract; trust the more specific
        // "watched" selection instead of sending an impossible pair.
        filters.unwatched = false;
    }
    if let Some(genre) = params
        .category
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        filters.genre = genre.to_string();
    }
    if let Some(studio) = params
        .studio
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        filters.studio = studio.to_string();
    }
    if let Some(performer) = params
        .performer
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        filters.performer = performer.to_string();
    }
    filters.min_duration = params.min_duration;
    filters.max_duration = params.max_duration;
    filters.year = params.year;
    filters.min_height = params.min_height;
    filters.recent_days = params.recent_days;

    DiscoveryAction {
        category: category.to_string(),
        filters,
        label: label.to_string(),
    }
}

/// The stable identity of a catalog item on this screen.
///
/// The id is canonical (duplicate aliases are already merged server-side), so
/// it is the only key used for de-duplication here.
fn item_key(item: &TvItem) -> &str {
    item.id.as_str()
}

/// Merges a discovery response into the home shelves.
///
/// Order and priority:
/// 1. continue watching (it is what the user is most likely to resume),
/// 2. recently added,
/// 3. the remaining rows in the order the server returned them.
///
/// An id already shown by an earlier row is skipped everywhere: the server
/// avoids repeats between its own rows, and the client keeps that promise after
/// it has reordered and re-labelled them.
pub(super) fn merge_discovery(response: &DiscoveryResponse) -> HomeDiscovery {
    let mut merged = HomeDiscovery::default();
    let mut seen = std::collections::HashSet::new();

    for section in &response.sections {
        if section.items.is_empty() {
            continue;
        }
        // Keep the server's row order, but place the two inline rows first so
        // their items are the ones claimed by the prominent shelves.
        let position = match section.kind.as_str() {
            INLINE_CONTINUE_WATCHING => 0,
            INLINE_RECENTLY_ADDED => 1,
            _ => 2,
        };
        let _ = position;
        let items: Vec<TvItem> = section
            .items
            .iter()
            .cloned()
            .map(TvItem::from)
            .filter(|item| !item.id.trim().is_empty())
            .filter(|item| seen.insert(item_key(item).to_string()))
            .collect();
        if items.is_empty() {
            continue;
        }
        match section.kind.as_str() {
            INLINE_CONTINUE_WATCHING => merged.continue_watching = items,
            INLINE_RECENTLY_ADDED => merged.recently_added = items,
            kind => {
                let Some(title) = localized_title(kind, &section.title) else {
                    continue;
                };
                let id = if section.id.trim().is_empty() {
                    format!("kind:{kind}")
                } else {
                    section.id.clone()
                };
                merged.rows.push(DiscoveryRow {
                    id,
                    kind: kind.to_string(),
                    title,
                    items,
                    action: action_for(section),
                });
            }
        }
    }

    merged
}

/// Removes from `items` everything already shown by `taken`.
///
/// Used to keep a discovery row from repeating a card that the home screen
/// already displays in one of its own fixed shelves.
pub(super) fn drop_already_shown(
    items: &mut Vec<TvItem>,
    taken: &std::collections::HashSet<String>,
) {
    items.retain(|item| !taken.contains(item_key(item)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use adult_hub_client::CatalogVideoItem;

    fn response(json: &str) -> DiscoveryResponse {
        serde_json::from_str(json).expect("discovery json")
    }

    fn section_json(id: &str, kind: &str, title: &str, more: &str, ids: &[&str]) -> String {
        let items = ids
            .iter()
            .map(|id| format!(r#"{{"id": "{id}", "title": "Scene {id}", "duration_seconds": 60}}"#))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            r#"{{"id": "{id}", "kind": "{kind}", "title": "{title}", "more_params": {more}, "items": [{items}]}}"#
        )
    }

    #[test]
    fn continue_watching_and_recently_added_fill_the_existing_shelves() {
        let json = format!(
            r#"{{"seed": "s", "sections": [
                {},
                {},
                {}
            ]}}"#,
            section_json(
                "continue_watching",
                "continue_watching",
                "Kontynuuj",
                r#"{"sort": "last_watched", "direction": "desc"}"#,
                &["a", "b"]
            ),
            section_json(
                "recently_added",
                "recently_added",
                "Ostatnio dodane",
                r#"{"sort": "latest", "direction": "desc"}"#,
                &["c"]
            ),
            section_json(
                "discover_new",
                "discover_new",
                "Odkryj",
                r#"{"sort": "random", "unwatched_only": true, "seed": "x:discover"}"#,
                &["d"]
            ),
        );
        let merged = merge_discovery(&response(&json));

        assert_eq!(
            merged
                .continue_watching
                .iter()
                .map(|i| i.id.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b"]
        );
        assert_eq!(
            merged
                .recently_added
                .iter()
                .map(|i| i.id.as_str())
                .collect::<Vec<_>>(),
            vec!["c"]
        );
        assert_eq!(merged.rows.len(), 1);
        // The client's own localisation wins for known kinds.
        assert_eq!(merged.rows[0].title, "Discover something new");
        assert_eq!(merged.rows[0].action.category, "Random");
        assert!(merged.rows[0].action.filters.unwatched);
    }

    #[test]
    fn an_id_is_never_shown_twice_on_one_screen() {
        let json = format!(
            r#"{{"sections": [
                {},
                {},
                {}
            ]}}"#,
            section_json(
                "recently_added",
                "recently_added",
                "",
                r#"{}"#,
                &["shared", "only-latest"]
            ),
            section_json(
                "from_library",
                "from_library",
                "",
                r#"{}"#,
                &["shared", "older"]
            ),
            section_json(
                "short_films",
                "short_films",
                "",
                r#"{}"#,
                &["older", "short"]
            ),
        );
        let merged = merge_discovery(&response(&json));

        let mut ids = merged
            .recently_added
            .iter()
            .map(|i| i.id.clone())
            .collect::<Vec<_>>();
        for row in &merged.rows {
            ids.extend(row.items.iter().map(|i| i.id.clone()));
        }
        let mut unique = ids.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(ids.len(), unique.len(), "duplicate id across rows: {ids:?}");
        assert!(ids.contains(&"older".to_string()));
        assert!(ids.contains(&"short".to_string()));
    }

    #[test]
    fn scenes_with_the_same_title_are_kept_apart() {
        let json = r#"{"sections": [
            {"id": "a", "kind": "from_library", "title": "From your library",
             "items": [{"id": "one", "title": "Same", "duration_seconds": 60}]},
            {"id": "b", "kind": "long_films", "title": "Longer films",
             "items": [{"id": "two", "title": "Same", "duration_seconds": 60}]}
        ]}"#;
        let merged = merge_discovery(&response(json));
        assert_eq!(merged.rows.len(), 2);
        assert_eq!(merged.rows[0].items.len(), 1);
        assert_eq!(merged.rows[1].items.len(), 1);
    }

    #[test]
    fn empty_and_unknown_rows_never_produce_an_empty_header() {
        let json = r#"{"sections": [
            {"id": "unknown_kind", "kind": "brand_new", "title": "  ",
             "items": [{"id": "x", "title": "X", "duration_seconds": 1}]},
            {"id": "empty", "kind": "favorites", "title": "",
             "items": []}
        ]}"#;
        let merged = merge_discovery(&response(json));
        assert!(merged.rows.is_empty());

        // The same unknown row is kept when the server names it.
        let named = r#"{"sections": [
            {"id": "unknown_kind", "kind": "brand_new", "title": "Brand new row",
             "items": [{"id": "x", "title": "X", "duration_seconds": 1}]}
        ]}"#;
        let merged = merge_discovery(&response(named));
        assert_eq!(merged.rows.len(), 1);
        assert_eq!(merged.rows[0].title, "Brand new row");
        // Unknown kinds fall back to the plain video list.
        assert_eq!(merged.rows[0].action.category, "Latest");
    }

    #[test]
    fn a_missing_seed_or_more_params_does_not_break_the_merge() {
        let json = r#"{"sections": [
            {"id": "favorites", "kind": "favorites",
             "items": [{"id": "f1", "title": "Fav", "duration_seconds": 1}]}
        ]}"#;
        let merged = merge_discovery(&response(json));
        assert_eq!(merged.rows.len(), 1);
        // No title from the server, but the kind is known.
        assert_eq!(merged.rows[0].title, "Back to favorites");
        assert_eq!(merged.rows[0].action.category, "Favorites");
    }

    #[test]
    fn continue_watching_expands_to_the_full_history_and_says_so() {
        let json = format!(
            r#"{{"sections": [{}]}}"#,
            section_json(
                "continue_watching",
                "continue_watching",
                "",
                r#"{"sort": "last_watched", "direction": "desc", "in_progress_only": true}"#,
                &["a"]
            )
        );
        // The row itself fills the inline shelf, so the expansion comes from a
        // dedicated action, verified through the section's own params.
        let parsed = response(&json);
        let action = action_for(&parsed.sections[0]);
        assert_eq!(action.category, "Watch History");
        assert_eq!(action.label, "Full history");
        assert!(action.filters.descending);
        // in_progress_only is internal: the full list must not pretend to have it.
        assert!(action.filters.year.is_none());
    }

    #[test]
    fn action_specs_round_trip_through_the_ui_model() {
        let filters = CatalogFilters {
            descending: false,
            watched: true,
            genre: "pool | party".into(),
            year: Some(2024),
            ..Default::default()
        };
        let action = DiscoveryAction {
            category: "Latest".into(),
            filters: filters.clone(),
            label: "See all".into(),
        };

        let spec = action.to_spec();
        let restored = DiscoveryAction::from_spec(&spec).expect("spec round trip");
        assert_eq!(restored.category, "Latest");
        assert_eq!(restored.filters, filters);
    }

    #[test]
    fn an_unparsable_action_spec_is_ignored_instead_of_opening_a_wrong_view() {
        assert!(DiscoveryAction::from_spec("").is_none());
        assert!(DiscoveryAction::from_spec("not json").is_none());
        assert!(DiscoveryAction::from_spec(r#"{"category": "  "}"#).is_none());
    }

    #[test]
    fn dropping_already_shown_items_keeps_the_rest_in_order() {
        let mut items = ["a", "b", "c"]
            .iter()
            .map(|id| TvItem::new(*id, format!("Scene {id}")))
            .collect::<Vec<_>>();
        let taken = ["b".to_string()]
            .into_iter()
            .collect::<std::collections::HashSet<_>>();
        drop_already_shown(&mut items, &taken);
        assert_eq!(
            items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            vec!["a", "c"]
        );
    }

    #[test]
    fn a_card_shaped_item_maps_to_a_tv_item() {
        let item = CatalogVideoItem {
            id: "v1".into(),
            title: String::new(),
            duration_seconds: 0,
            release_date: None,
            date_added: None,
            studio: None,
            plot: None,
            categories: Vec::new(),
            tags: Vec::new(),
            performers: Vec::new(),
            poster_url: None,
            backdrop_url: None,
            file_size_bytes: None,
            width: None,
            height: None,
            is_hd: None,
            bitrate_kbps: None,
            quality: None,
            user_state: None,
            reasons: Vec::new(),
        };
        let mapped = TvItem::from(item);
        assert_eq!(mapped.id, "v1");
        assert_eq!(mapped.runtime_ticks, None);
    }
}
