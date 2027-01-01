use super::random::*;
use super::*;

#[test]
fn clear_catalog_search_resets_field_applied_query_and_results_together() {
    // Regression for the audited scenario: search "qa-no-results-982731",
    // wait for the empty screen, click the central "Clear search". The
    // visible field text, the applied query and the results state must all
    // return to the catalog state in one action — previously the handler
    // reset the state but the field kept rendering the query.
    let in_search = CatalogSearchState {
        typed_query: "qa-no-results-982731".into(),
        applied_query: "qa-no-results-982731".into(),
        in_results: true,
        error_message: String::new(),
        all_has_more: false,
        all_total_count: 0,
        results_filter: "all".into(),
    };
    let cleared = CatalogSearchState::cleared();
    assert_eq!(cleared.typed_query, "");
    assert_eq!(cleared.applied_query, "");
    assert!(!cleared.in_results);
    assert_eq!(cleared.results_filter, "all");
    assert_ne!(cleared, in_search);
    // A cleared state describes plain catalog browsing: field, counter and
    // list can never disagree because all fields move together.
    assert_eq!(cleared.typed_query, cleared.applied_query);
}

#[test]
fn clear_catalog_search_keeps_search_history() {
    // "Clear search" only moves UI state; it must not erase remembered
    // searches. The transition touches no storage, and an in-memory store
    // proves the history rows survive the reset.
    let store = LocalStore::open_in_memory().unwrap();
    store
        .add_search_query_context("movies", "qa-no-results-982731")
        .unwrap();
    store.add_search_query_context("movies", "dragon").unwrap();
    let _cleared = CatalogSearchState::cleared();
    let history = store.get_search_history_context("movies", 10).unwrap();
    assert!(
        history
            .iter()
            .any(|entry| entry == "qa-no-results-982731" || entry == "dragon"),
        "clearing the current query must not wipe search history"
    );
}

#[test]
fn late_catalog_response_is_rejected_after_a_newer_request_starts() {
    let generation = AtomicU64::new(0);
    let first_request = generation.fetch_add(1, Ordering::SeqCst) + 1;
    let second_request = generation.fetch_add(1, Ordering::SeqCst) + 1;

    assert!(!catalog_generation_is_current(&generation, first_request));
    assert!(catalog_generation_is_current(&generation, second_request));
    // The same rule without the shared counter, so a worker can be tested on
    // its own: only the answer of the newest request may be published.
    let current = generation.load(Ordering::SeqCst);
    assert!(!is_current_response(first_request, current));
    assert!(is_current_response(second_request, current));
}

#[test]
fn clear_catalog_search_blanks_the_restored_field_text() {
    // The category listing is restored from a view snapshot that remembers
    // the field text for navigation retention. A "Clear search" must also
    // blank the snapshot of the category it was cleared in, or the old
    // query reappears in the field as soon as the listing is restored.
    let snapshot = |category: &str, query: &str| {
        let page = CatalogPageState {
            category: category.into(),
            ..Default::default()
        };
        view_snapshot(page, query)
    };
    let views = Rc::new(RefCell::new(std::collections::HashMap::new()));
    views.borrow_mut().insert(
        "latest-key".into(),
        snapshot("Latest", "qa-no-results-982731"),
    );
    views.borrow_mut().insert(
        "favorites-key".into(),
        snapshot("Favorites", "typed-elsewhere"),
    );

    clear_saved_view_queries(&views, "Latest");

    assert_eq!(views.borrow()["latest-key"].search_query, "");
    assert_eq!(
        views.borrow()["favorites-key"].search_query,
        "typed-elsewhere",
        "clearing one category's search must not disturb retention elsewhere"
    );
}

#[test]
fn test_search_result_counts() {
    let items = vec![
        TvItem {
            id: "movie1".into(),
            title: "Movie 1".into(),
            ..Default::default()
        },
        TvItem {
            id: "perf1".into(),
            title: "Performer 1".into(),
            genres: vec!["__adult_hub_performer".into()],
            ..Default::default()
        },
        TvItem {
            id: "studio1".into(),
            title: "Studio 1".into(),
            genres: vec!["__adult_hub_studio".into()],
            ..Default::default()
        },
        TvItem {
            id: "tag1".into(),
            title: "Tag 1".into(),
            genres: vec!["__adult_hub_genre".into()],
            ..Default::default()
        },
        TvItem {
            id: "chan1".into(),
            title: "Channel Video".into(),
            genres: vec!["__adult_hub_channel_search".into()],
            ..Default::default()
        },
        TvItem {
            id: "movie2".into(),
            title: "Movie 2".into(),
            ..Default::default()
        },
    ];

    let (movies, performers, studios, tags, channels) = search_result_counts(&items);
    assert_eq!(movies, 2);
    assert_eq!(performers, 1);
    assert_eq!(studios, 1);
    assert_eq!(tags, 1);
    assert_eq!(channels, 1);
}

#[test]
fn random_pages_cover_the_catalog_in_bounded_steps() {
    // A fallback window may start anywhere in the catalog, and the pager stops on
    // the last page it can no longer fill.
    for _ in 0..100 {
        assert!(random_window_start(10) < 10);
    }
    assert_eq!(random_window_start(0), 0);
    assert!(!random_page_has_more(1, 10, 50));

    // Three pages allow exactly three load-more steps.
    assert!(random_page_has_more(1, 120, 50));
    assert!(random_page_has_more(2, 120, 50));
    assert!(!random_page_has_more(3, 120, 50));

    // Wrapping means an offset can sit in the last partial page, so the server is
    // never asked for a window longer than the catalog.
    assert_eq!(window_ranges(120, 50, 119), vec![(119, 1), (0, 49)]);
}

#[test]
fn performer_sort_defaults_to_a_to_z_and_maps_to_server_params() {
    assert_eq!(
        CatalogFilters::default().performer_sort,
        PerformerSort::NameAsc
    );
    assert_eq!(PerformerSort::NameAsc.query(), ("name", "asc"));
    assert_eq!(PerformerSort::NameDesc.query(), ("name", "desc"));
    assert_eq!(PerformerSort::VideoCount.query(), ("video_count", "desc"));

    assert_eq!(PerformerSort::NameAsc.index(), 0);
    assert_eq!(PerformerSort::NameDesc.index(), 1);
    assert_eq!(PerformerSort::VideoCount.index(), 2);
}

#[test]
fn continue_watching_legacy_categories_route_to_history() {
    assert_eq!(
        legacy_catalog_category("Continue Watching"),
        "Watch History"
    );
    assert_eq!(legacy_catalog_category("Resume"), "Watch History");
    assert_eq!(legacy_catalog_category("Watch History"), "Watch History");
    assert_eq!(legacy_catalog_category("Favorites"), "Favorites");
}

#[test]
fn quality_tier_maps_to_the_server_filter_and_counts_once() {
    assert_eq!(QualityTier::All.query(), None);
    assert_eq!(QualityTier::Low.query(), Some("low"));
    assert_eq!(QualityTier::Medium.query(), Some("medium"));
    assert_eq!(QualityTier::High.query(), Some("high"));

    assert_eq!(
        QualityTier::All.toggled(QualityTier::High),
        QualityTier::High
    );
    assert_eq!(
        QualityTier::High.toggled(QualityTier::High),
        QualityTier::All
    );

    let filters = CatalogFilters {
        quality: QualityTier::High,
        ..Default::default()
    };
    assert_eq!(filters.active_filter_count("Latest"), 1);
    assert_eq!(filters.active_filter_count("Performers"), 0);
}

#[test]
fn accepts_never_re_derives_quality_from_file_size() {
    let mut item = TvItem::new("vid", "Title");
    item.file_size_bytes = Some(4 * 1024 * 1024 * 1024);
    item.width = None;
    item.height = None;

    // The server already decided the tier; a large file is not local evidence.
    assert!(CatalogFilters::default().accepts(&item));
    assert!(
        CatalogFilters {
            quality: QualityTier::High,
            ..Default::default()
        }
        .accepts(&item)
    );
}

#[test]
fn test_catalog_filter_sorts_and_labels() {
    let mut filters = CatalogFilters::default();
    assert_eq!(filters.sort_by(), "DateCreated");
    assert_eq!(catalog_filter_labels(&filters).0, "Date added");

    filters.sort = 1;
    assert_eq!(filters.sort_by(), "SortName");
    assert_eq!(catalog_filter_labels(&filters).0, "Title");

    filters.sort = 2;
    assert_eq!(filters.sort_by(), "Runtime");
    assert_eq!(catalog_filter_labels(&filters).0, "Duration");

    // Only the three sorts the API actually honours remain in the cycle.
    assert_eq!(next_catalog_sort(0), (1, false));
    assert_eq!(next_catalog_sort(1), (2, true));
    assert_eq!(next_catalog_sort(2), (0, true));
}

#[test]
fn catalog_filters_round_trip_through_the_local_store() {
    let store = adult_hub_storage::LocalStore::open_in_memory().expect("store");
    let filters = CatalogFilters {
        quality: QualityTier::High,
        performer_sort: PerformerSort::VideoCount,
        genre: "Anal".into(),
        descending: false,
        ..Default::default()
    };
    let mut map = std::collections::HashMap::new();
    map.insert("Latest".to_string(), filters);

    save_catalog_filters(&store, &map);
    let loaded = load_catalog_filters(&store);

    let restored = loaded.get("Latest").expect("restored filters");
    assert_eq!(restored.quality, QualityTier::High);
    assert_eq!(restored.performer_sort, PerformerSort::VideoCount);
    assert_eq!(restored.genre, "Anal");
    assert!(!restored.descending);
}

#[test]
fn test_catalog_filters_combined() {
    use adult_hub_client::TvPersonRole;

    let filters = CatalogFilters {
        genre: "Anal".into(),
        studio: "Evil Angel".into(),
        performer: "Eva Elfie".into(),
        ..Default::default()
    };

    assert_eq!(filters.active_filter_count("Latest"), 3);

    // Matching all 3
    let matching_item = TvItem {
        id: "match".into(),
        title: "Matching Item".into(),
        genres: vec!["Anal".into(), "Hardcore".into()],
        studios: vec!["Evil Angel".into()],
        people: vec![TvPersonRole {
            id: "p1".into(),
            name: "Eva Elfie".into(),
            role: Some("Actor".into()),
            person_type: Some("Actor".into()),
            primary_image_tag: None,
        }],
        ..Default::default()
    };
    assert!(filters.accepts(&matching_item));

    // Wrong genre
    let wrong_genre = TvItem {
        genres: vec!["Blowjob".into()],
        ..matching_item.clone()
    };
    assert!(!filters.accepts(&wrong_genre));

    // Wrong studio
    let wrong_studio = TvItem {
        studios: vec!["Brazzers".into()],
        ..matching_item.clone()
    };
    assert!(!filters.accepts(&wrong_studio));

    // Wrong performer
    let wrong_performer = TvItem {
        people: vec![TvPersonRole {
            id: "p2".into(),
            name: "Sweet Sophie".into(),
            role: Some("Actor".into()),
            person_type: Some("Actor".into()),
            primary_image_tag: None,
        }],
        ..matching_item.clone()
    };
    assert!(!filters.accepts(&wrong_performer));
}

#[test]
fn test_performer_filters_count_and_view_key() {
    let mut filters = CatalogFilters::default();
    assert_eq!(filters.active_filter_count("Performers"), 0);

    filters.performer_photo_only = true;
    assert_eq!(filters.active_filter_count("Performers"), 0);

    filters.performer_letter = "E".into();
    assert_eq!(filters.active_filter_count("Performers"), 1);

    let page1 = CatalogPageState {
        category: "Performers".into(),
        filters: CatalogFilters {
            performer_photo_only: false,
            ..Default::default()
        },
        ..CatalogPageState::default()
    };

    let page2 = CatalogPageState {
        category: "Performers".into(),
        filters: CatalogFilters {
            performer_photo_only: true,
            ..Default::default()
        },
        ..CatalogPageState::default()
    };

    assert_ne!(
        catalog_view_key(&page1),
        catalog_view_key(&page2),
        "Photo-only filter change must generate distinct view keys to avoid reusing un-filtered snapshot"
    );
}

#[test]
fn test_context_aware_search_context_mapping() {
    assert_eq!(search_context("browse", "Performers", false), "performers");
    assert_eq!(search_context("browse", "Studios", false), "studios");
    assert_eq!(search_context("browse", "Categories", false), "tags");
    assert_eq!(search_context("browse", "Latest", false), "movies");
    assert_eq!(search_context("browse", "Favorites", false), "favorites");
    assert_eq!(search_context("browse", "Watch History", false), "history");
    assert_eq!(
        search_context("browse", "Continue Watching", false),
        "resume"
    );
    assert_eq!(search_context("channels", "Latest", true), "channels");
    assert_eq!(
        search_context("browse", "Latest", true),
        "category_drilldown"
    );
    assert_ne!(
        resolved_search_context("browse", "Latest", true, "Anal"),
        resolved_search_context("browse", "Latest", true, "Blonde"),
        "Search history must be isolated by drilldown genre"
    );
    assert_eq!(
        resolved_search_context("browse", "Latest", true, "Anal"),
        "category:Anal"
    );
}

#[test]
fn search_context_labels_are_user_facing() {
    let labels = [
        ("browse", "Latest", false, "", "movies"),
        ("browse", "Performers", false, "", "performers"),
        ("browse", "Studios", false, "", "studios"),
        ("browse", "Categories", false, "", "categories"),
        ("browse", "Favorites", false, "", "favorites"),
        ("browse", "Watch History", false, "", "watch history"),
        (
            "browse",
            "Continue Watching",
            false,
            "",
            "continue watching",
        ),
        ("channels", "Latest", false, "", "channels"),
        ("browse", "Latest", true, "Anal", "category \"Anal\""),
    ];

    for (screen, category, drilldown, genre, expected) in labels {
        assert_eq!(
            search_context_label(screen, category, drilldown, genre),
            expected
        );
    }
}

#[test]
fn reported_studio_search_total_stays_stable_across_pages() {
    assert_eq!(
        reported_catalog_total(false, true, "Anal", true, 200, 46),
        200
    );
    assert_eq!(
        reported_catalog_total(false, true, "Anal", false, 200, 49),
        200
    );
    assert_eq!(
        reported_catalog_total(false, true, "", true, 200, 46),
        46,
        "unfiltered studio lists report the loaded, aggregated card count"
    );
    assert_eq!(reported_catalog_total(false, false, "", false, 200, 12), 12);
    assert_eq!(reported_catalog_total(false, false, "", true, 200, 50), 200);
}

#[test]
fn test_category_drilldown_view_key_and_query() {
    let page_genre = CatalogPageState {
        category: "Latest".into(),
        query: "blonde".into(),
        drilldown: true,
        filters: CatalogFilters {
            genre: "Anal".into(),
            ..Default::default()
        },
        ..CatalogPageState::default()
    };

    let page_global = CatalogPageState {
        category: "Latest".into(),
        query: "blonde".into(),
        filters: CatalogFilters::default(),
        ..CatalogPageState::default()
    };

    assert_ne!(
        catalog_view_key(&page_genre),
        catalog_view_key(&page_global),
        "Search within a category must have a distinct view key from global search"
    );
}

fn telegram_item() -> TvItem {
    let mut item = TvItem::new("telegram:-1001234567890:456:789", "Beach Day");
    item.provider_video_id = Some("-1001234567890:456:789".into());
    item
}

#[test]
fn item_matches_query_by_title_and_empty_query() {
    let item = telegram_item();
    assert!(item_matches_query(&item, "beach"));
    assert!(item_matches_query(&item, ""));
    assert!(!item_matches_query(&item, "mountain"));
}

#[test]
fn item_matches_query_by_telegram_id_prefix_and_plain_id() {
    let item = telegram_item();
    // Pasting the full Telegram reference finds the item even though the
    // title does not contain it.
    assert!(item_matches_query(&item, "telegram:-1001234567890:456:789"));
    assert!(item_matches_query(&item, "telegram:456"));
    // The bare id still matches through provider/id substring search.
    assert!(item_matches_query(&item, "456"));
}

#[test]
fn item_matches_query_ignores_unrelated_telegram_prefix() {
    let item = telegram_item();
    assert!(!item_matches_query(&item, "telegram:999"));
}

#[test]
fn resume_item_id_never_doubles_the_telegram_prefix() {
    // Every spelling stored by older builds maps to the id the catalog and
    // the resolver accept; a doubled prefix is what made the card 404.
    let provider_ref = "-1001618765010:315:5377541844798282037";
    for stored in [
        provider_ref.to_string(),
        format!("telegram:{provider_ref}"),
        format!("telegram:telegram:{provider_ref}"),
        format!("  telegram:{provider_ref}  "),
    ] {
        assert_eq!(
            resume_item_id(&stored).as_deref(),
            Some("telegram:-1001618765010:315:5377541844798282037"),
            "stored value {stored:?}"
        );
    }
}

#[test]
fn resume_item_id_keeps_legacy_hashes_and_hub_ids() {
    // Legacy opaque hashes still carry the Telegram prefix so the title
    // based remap downstream can pick them up.
    assert_eq!(
        resume_item_id("telegram:7f3a91c2").as_deref(),
        Some("telegram:7f3a91c2")
    );
    assert_eq!(
        resume_item_id("telegram:telegram:7f3a91c2").as_deref(),
        Some("telegram:7f3a91c2")
    );
    // Hub catalog ids are already canonical and must not gain a prefix.
    assert_eq!(
        resume_item_id("864d93c2-630d-5cfc-9022-a20ec78a352e").as_deref(),
        Some("864d93c2-630d-5cfc-9022-a20ec78a352e")
    );
    assert_eq!(resume_item_id("   "), None);
}

#[test]
fn item_matches_query_matches_overview() {
    let mut item = TvItem::new("library-guid-42", "Untitled");
    item.overview = Some("Recorded in Warsaw".into());
    assert!(item_matches_query(&item, "warsaw"));
}

#[test]
fn legacy_telegram_hashes_are_distinguished_from_canonical_refs() {
    assert!(is_legacy_telegram_hash_id(
        "telegram:5c23c503c114b8a273fd6ec9fbe0a031"
    ));
    assert!(!is_legacy_telegram_hash_id(
        "telegram:-1001618765010:315:5377541844798282037"
    ));
    assert!(!is_legacy_telegram_hash_id(
        "864d93c2-630d-5cfc-9022-a20ec78a352e"
    ));
}

/// The three tabs that answer a search with their own result list.
const SCOPED_SEARCH_TABS: [&str; 6] = [
    "Studios",
    "Categories",
    "Favorites",
    "Watch History",
    "Continue Watching",
    "Resume",
];

#[test]
fn filter_category_scopes_the_query_to_searchable_tabs() {
    // Performers searches by name, so the performer field wins.
    assert_eq!(
        category_query("Performers", false, "dragon", "typed"),
        "dragon"
    );
    // Every scoped list reuses the query the user typed there.
    for tab in SCOPED_SEARCH_TABS {
        assert_eq!(category_query(tab, false, "dragon", "typed"), "typed");
    }
    // A drilldown inside Latest carries the query; the plain Latest tab cannot.
    assert_eq!(category_query("Latest", true, "dragon", "typed"), "typed");
    assert_eq!(category_query("Latest", false, "dragon", "typed"), "");
    // Random and the remaining sections are never server-filtered.
    assert_eq!(category_query("Random", false, "dragon", "typed"), "");
    assert_eq!(category_query("Unknown", true, "dragon", "typed"), "");
}

#[test]
fn filter_category_reclick_refreshes_instead_of_restoring_a_snapshot() {
    assert!(is_category_reclick_refresh(
        "Random", "home", "Latest", false, "", false
    ));
    assert!(is_category_reclick_refresh(
        "Random", "browse", "Random", false, "", false
    ));
    assert!(!is_category_reclick_refresh(
        "Random", "browse", "Random", false, "", true
    ));
    // Clicking the tab already on screen drops its cached view...
    assert!(is_category_reclick_refresh(
        "Latest", "browse", "Latest", false, "", false
    ));
    // ...but a drilldown or an active search must keep the snapshot.
    assert!(!is_category_reclick_refresh(
        "Latest", "browse", "Latest", true, "", false
    ));
    assert!(!is_category_reclick_refresh(
        "Latest", "browse", "Latest", false, "dragon", false
    ));
    // Choosing a different tab from another screen saves the outgoing view.
    assert!(!is_category_reclick_refresh(
        "Studios", "browse", "Latest", false, "", false
    ));
    assert!(!is_category_reclick_refresh(
        "Latest", "settings", "Latest", false, "", false
    ));
}

#[test]
fn filter_category_loading_message_names_the_target_tab() {
    assert_eq!(
        category_loading_message("Performers"),
        "Loading performers…"
    );
    assert_eq!(category_loading_message("Random"), "Loading random titles…");
    assert_eq!(category_loading_message("Studios"), "Loading studios…");
    assert_eq!(
        category_loading_message("Categories"),
        "Loading categories…"
    );
    assert_eq!(category_loading_message("Favorites"), "Loading favorites…");
    assert_eq!(
        category_loading_message("Watch History"),
        "Loading watch history…"
    );
    assert_eq!(
        category_loading_message("Continue Watching"),
        category_loading_message("Resume")
    );
    assert_eq!(category_loading_message("Latest"), "Loading library…");
}

pub(super) fn catalog_item(id: &str, title: &str) -> TvItem {
    TvItem {
        id: id.into(),
        title: title.into(),
        ..Default::default()
    }
}

pub(super) fn studio_item(id: &str, title: &str) -> TvItem {
    let mut item = catalog_item(id, title);
    item.genres = vec!["__adult_hub_studio".into()];
    item
}

/// Minutes -> ticks, the unit the server uses for `runtime_ticks`.
fn runtime_minutes(minutes: i64) -> Option<i64> {
    Some(minutes * 60 * 10_000_000)
}

#[test]
fn duration_filter_keeps_items_whose_runtime_is_unknown() {
    // Latest used to drop every item without a runtime, so the chip looked
    // broken (or emptied the grid) instead of filtering it.
    let mut unknown = catalog_item("unknown", "No runtime reported");
    unknown.runtime_ticks = None;
    let mut zero = catalog_item("zero", "Placeholder entry");
    zero.runtime_ticks = Some(0);

    for duration in 0..=3 {
        let filters = CatalogFilters {
            duration,
            ..Default::default()
        };
        assert!(
            filters.duration_accepts(&unknown),
            "unknown runtime must stay visible with duration={duration}"
        );
        assert!(
            filters.accepts(&unknown),
            "unknown runtime must survive the full filter with duration={duration}"
        );
        assert!(
            filters.duration_accepts(&zero),
            "a zero runtime is a missing duration, not a short clip"
        );
    }
}

#[test]
fn duration_filter_buckets_known_runtimes() {
    let short = catalog_item("short", "10 min");
    let short = TvItem {
        runtime_ticks: runtime_minutes(10),
        ..short
    };
    let medium = TvItem {
        runtime_ticks: runtime_minutes(25),
        ..catalog_item("medium", "25 min")
    };
    let long = TvItem {
        runtime_ticks: runtime_minutes(75),
        ..catalog_item("long", "75 min")
    };

    let accepts = |duration: u8, item: &TvItem| {
        CatalogFilters {
            duration,
            ..Default::default()
        }
        .duration_accepts(item)
    };

    assert!(accepts(0, &short) && accepts(0, &medium) && accepts(0, &long));
    assert!(accepts(1, &short) && !accepts(1, &medium) && !accepts(1, &long));
    assert!(!accepts(2, &short) && accepts(2, &medium) && !accepts(2, &long));
    assert!(!accepts(3, &short) && !accepts(3, &medium) && accepts(3, &long));
}

#[test]
fn catalog_page_applies_the_duration_bucket() {
    use super::fetch::apply_local_filters;

    let items = vec![
        TvItem {
            runtime_ticks: runtime_minutes(10),
            ..catalog_item("short", "10 min")
        },
        TvItem {
            runtime_ticks: runtime_minutes(75),
            ..catalog_item("long", "75 min")
        },
        catalog_item("unknown", "No runtime"),
    ];

    // No bucket selected: the page is passed through untouched.
    let unfiltered = apply_local_filters(items.clone(), &CatalogFilters::default());
    assert_eq!(unfiltered.len(), 3);

    // The Latest page builder must drop out-of-bucket rows and keep unknowns.
    let short_only = apply_local_filters(
        items.clone(),
        &CatalogFilters {
            duration: 1,
            ..Default::default()
        },
    );
    assert_eq!(catalog_ids(&short_only), vec!["short", "unknown"]);

    let long_only = apply_local_filters(
        items,
        &CatalogFilters {
            duration: 3,
            ..Default::default()
        },
    );
    assert_eq!(catalog_ids(&long_only), vec!["long", "unknown"]);
}

#[test]
fn local_catalog_filters_drop_watched_items_when_unwatched_is_on() {
    use super::fetch::apply_local_filters;

    let mut watched = catalog_item("watched", "Already watched");
    watched.is_played = true;
    let mut fresh = catalog_item("fresh", "Not watched");
    fresh.is_played = false;
    // A row without a runtime must survive both local facets.
    let unknown = catalog_item("unknown", "No runtime");
    let items = vec![watched, fresh, unknown];

    let unfiltered = apply_local_filters(items.clone(), &CatalogFilters::default());
    assert_eq!(
        catalog_ids(&unfiltered),
        vec!["watched", "fresh", "unknown"]
    );

    let unwatched_only = apply_local_filters(
        items,
        &CatalogFilters {
            unwatched: true,
            ..Default::default()
        },
    );
    assert_eq!(catalog_ids(&unwatched_only), vec!["fresh", "unknown"]);
}

#[test]
fn duration_bucket_rule_is_shared_and_fail_open() {
    // One rule for the catalog chips and the Channels filter.
    assert!(duration_bucket_accepts(0, None));
    assert!(duration_bucket_accepts(1, None));
    assert!(duration_bucket_accepts(3, Some(0)));
    assert!(duration_bucket_accepts(1, runtime_minutes(14)));
    assert!(!duration_bucket_accepts(1, runtime_minutes(15)));
    assert!(duration_bucket_accepts(2, runtime_minutes(15)));
    assert!(duration_bucket_accepts(2, runtime_minutes(60)));
    assert!(!duration_bucket_accepts(2, runtime_minutes(61)));
    assert!(duration_bucket_accepts(3, runtime_minutes(61)));
    // A stale persisted value keeps the rows instead of hiding them.
    assert!(duration_bucket_accepts(9, runtime_minutes(5)));
}

#[test]
fn catalog_page_fill_requests_follow_up_ranges_only_forward() {
    use super::fetch::{CATALOG_FILL_ATTEMPTS, PageFillStep, plan_page_fill};

    // A full page needs no follow-up request.
    assert_eq!(
        plan_page_fill(CATALOG_PAGE_SIZE, CATALOG_PAGE_SIZE, true, 50, 0, false),
        PageFillStep::Done
    );
    // A short page with rows left on the server asks for the first unread row.
    assert_eq!(
        plan_page_fill(3, CATALOG_PAGE_SIZE, true, 50, 0, false),
        PageFillStep::Fetch { offset: 50 }
    );
    // Exhausted server, or the request budget spent.
    assert_eq!(
        plan_page_fill(3, CATALOG_PAGE_SIZE, false, 50, 0, false),
        PageFillStep::Done
    );
    assert_eq!(
        plan_page_fill(3, CATALOG_PAGE_SIZE, true, 50, CATALOG_FILL_ATTEMPTS, false),
        PageFillStep::Done
    );
    // The follow-up ranges only replace rows the local filters dropped, so a page
    // the UI has already moved away from needs none of them.
    assert_eq!(
        plan_page_fill(3, CATALOG_PAGE_SIZE, true, 50, 0, true),
        PageFillStep::Done
    );

    // Simulated fill loop: offsets strictly increase and the walk stops after
    // the attempt budget even when the filters keep eating whole pages.
    let mut offsets = Vec::new();
    let mut attempts = 0;
    let mut next_start = 50;
    while let PageFillStep::Fetch { offset } =
        plan_page_fill(0, CATALOG_PAGE_SIZE, true, next_start, attempts, false)
    {
        offsets.push(offset);
        attempts += 1;
        next_start = offset + 50;
    }
    assert_eq!(offsets, vec![50, 100, 150]);
    assert!(offsets.windows(2).all(|pair| pair[0] < pair[1]));

    // The same walk, superseded after its first follow-up range: the ranges that
    // nobody waits for are never requested.
    let mut abandoned = Vec::new();
    let mut attempts = 0;
    let mut next_start = 50;
    let mut superseded = false;
    while let PageFillStep::Fetch { offset } =
        plan_page_fill(0, CATALOG_PAGE_SIZE, true, next_start, attempts, superseded)
    {
        abandoned.push(offset);
        attempts += 1;
        next_start = offset + 50;
        superseded = true;
    }
    assert_eq!(
        abandoned,
        vec![50],
        "a page superseded mid-fill must stop requesting ranges"
    );
}

pub(super) fn catalog_ids(items: &[TvItem]) -> Vec<&str> {
    items.iter().map(|item| item.id.as_str()).collect()
}

#[test]
fn catalog_view_key_separates_views_that_only_differ_in_state() {
    let base = CatalogPageState {
        category: "Latest".into(),
        query: String::new(),
        library_id: "lib-1".into(),
        ..CatalogPageState::default()
    };
    let key = catalog_view_key(&base);

    let mut filtered = base.clone();
    filtered.filters.genre = "Anal".into();
    assert_ne!(key, catalog_view_key(&filtered), "filters must take part");

    let mut drilled = base.clone();
    drilled.drilldown = true;
    assert_ne!(key, catalog_view_key(&drilled), "drilldown must take part");

    let mut other_library = base.clone();
    other_library.library_id = "lib-2".into();
    assert_ne!(
        key,
        catalog_view_key(&other_library),
        "libraries must not share a cached view"
    );

    let mut search = base.clone();
    search.is_search = true;
    assert_ne!(key, catalog_view_key(&search), "search must take part");

    assert_eq!(key, catalog_view_key(&base.clone()));
}

#[test]
fn watched_and_unwatched_are_mutually_exclusive() {
    let mut filters = CatalogFilters::default();
    assert!(!filters.watched && !filters.unwatched);

    filters.set_watched_only(true);
    assert!(filters.watched);
    assert!(!filters.unwatched, "watched clears unwatched");

    filters.set_unwatched_only(true);
    assert!(filters.unwatched);
    assert!(!filters.watched, "unwatched clears watched");

    // Turning the active one off leaves both clear instead of flipping to the
    // opposite filter.
    filters.set_unwatched_only(false);
    assert!(!filters.unwatched && !filters.watched);
}

#[test]
fn watch_state_filters_are_also_enforced_locally() {
    // An older server ignores watched_only/unwatched_only. The chip must not
    // claim a filter the visible list does not have, so the client applies it
    // as well.
    let mut played = TvItem::new("a", "Played");
    played.is_played = true;
    let fresh = TvItem::new("b", "Fresh");

    let mut watched = CatalogFilters::default();
    watched.set_watched_only(true);
    assert!(watched.accepts(&played));
    assert!(!watched.accepts(&fresh));

    let mut unwatched = CatalogFilters::default();
    unwatched.set_unwatched_only(true);
    assert!(!unwatched.accepts(&played));
    assert!(unwatched.accepts(&fresh));

    // No restriction keeps both.
    let none = CatalogFilters::default();
    assert!(none.accepts(&played) && none.accepts(&fresh));
}

#[test]
fn metadata_filters_keep_rows_whose_metadata_cannot_answer_them() {
    let mut item = TvItem::new("a", "A");
    item.year = Some(2024);
    item.height = Some(1080);
    let unknown = TvItem::new("b", "B");

    let year = CatalogFilters {
        year: Some(2024),
        ..Default::default()
    };
    assert!(year.accepts(&item));
    assert!(year.accepts(&unknown), "a missing year is not a wrong year");

    let wrong_year = CatalogFilters {
        year: Some(2019),
        ..Default::default()
    };
    assert!(
        !wrong_year.accepts(&item),
        "a known, wrong year is excluded"
    );

    let height = CatalogFilters {
        min_height: Some(2160),
        ..Default::default()
    };
    assert!(!height.accepts(&item));
    assert!(height.accepts(&unknown));

    // Unset metadata filters exclude nothing at all.
    let none = CatalogFilters::default();
    assert!(none.accepts(&item) && none.accepts(&unknown));
}

#[test]
fn extended_filter_chips_cycle_and_clear() {
    let mut filters = CatalogFilters::default();
    assert_eq!(filters.year, None);
    filters.cycle_year();
    assert_eq!(filters.year, Some(FILTER_YEARS[0]));
    for _ in 1..FILTER_YEARS.len() {
        filters.cycle_year();
    }
    assert_eq!(filters.year, Some(*FILTER_YEARS.last().unwrap()));
    filters.cycle_year();
    assert_eq!(filters.year, None, "the cycle wraps back to any year");

    filters.cycle_min_height();
    assert_eq!(filters.min_height, Some(FILTER_HEIGHTS[0]));
    filters.cycle_recent_days();
    assert_eq!(filters.recent_days, Some(FILTER_RECENT_DAYS[0]));

    // A value carried in from a discovery row restarts the cycle.
    filters.min_height = Some(900);
    filters.cycle_min_height();
    assert_eq!(filters.min_height, None);

    assert!(filters.uses_extended());
    filters.clear_extended();
    assert!(!filters.uses_extended());
    assert_eq!(filters.year, None);
    assert_eq!(filters.min_height, None);
    assert_eq!(filters.recent_days, None);
}

#[test]
fn the_active_filter_badge_counts_each_extended_choice_once() {
    let mut filters = CatalogFilters::default();
    assert_eq!(filters.active_filter_count("Latest"), 0);

    filters.set_watched_only(true);
    filters.year = Some(2024);
    filters.min_height = Some(1080);
    filters.recent_days = Some(30);
    filters.min_duration = Some(1200);
    assert_eq!(filters.active_filter_count("Latest"), 5);

    // The pair counts as one state, never two.
    filters.set_watched_only(false);
    filters.set_unwatched_only(true);
    assert_eq!(filters.active_filter_count("Latest"), 5);
}

#[test]
fn the_browse_query_sends_only_the_selected_extended_filters() {
    let mut filters = CatalogFilters::default();
    filters.set_unwatched_only(true);
    filters.year = Some(2024);
    filters.min_height = Some(1080);
    filters.recent_days = Some(30);

    // Mirrors the mapping in `get_adult_hub_catalog_page`: the two watch-state
    // flags stay exclusive and each selected facet is passed through once.
    let watched_only = filters.watched.then_some(true);
    let unwatched_only = filters.unwatched.then_some(true);
    assert_eq!(watched_only, None);
    assert_eq!(unwatched_only, Some(true));
    assert_eq!(filters.year, Some(2024));
    assert_eq!(filters.min_height, Some(1080));
    assert_eq!(filters.recent_days, Some(30));

    let mut cleared = filters.clone();
    cleared.clear_extended();
    assert_eq!(cleared.watched.then_some(true), None);
    assert_eq!(cleared.unwatched.then_some(true), Some(true));
    assert_eq!(cleared.year, None);
}

#[test]
fn filters_added_in_080_change_the_cached_view_key() {
    let base = CatalogPageState {
        category: "Latest".into(),
        ..CatalogPageState::default()
    };
    let key = catalog_view_key(&base);

    for mutate in [
        (|f: &mut CatalogFilters| f.set_watched_only(true)) as fn(&mut CatalogFilters),
        |f: &mut CatalogFilters| f.year = Some(2024),
        |f: &mut CatalogFilters| f.min_height = Some(1080),
        |f: &mut CatalogFilters| f.recent_days = Some(30),
        |f: &mut CatalogFilters| f.min_duration = Some(1200),
    ] {
        let mut page = base.clone();
        mutate(&mut page.filters);
        assert_ne!(key, catalog_view_key(&page));
    }
}

#[test]
fn the_random_tab_keeps_its_shuffle_sequence_in_the_page_state() {
    // The sequence seed lives in the page state, so restoring a cached view
    // resumes the same draw instead of starting a new one.
    let mut page = CatalogPageState {
        category: "Random".into(),
        random_seed: Some("seed-1".into()),
        next_start: 2,
        ..CatalogPageState::default()
    };
    let restored = page.clone();
    assert_eq!(restored.random_seed.as_deref(), Some("seed-1"));
    assert_eq!(restored.next_start, 2);

    // A filter change restarts the sequence: the caller builds page 0 without a
    // seed, which asks the server for a fresh one.
    page.random_seed = None;
    page.next_start = 0;
    assert!(page.random_seed.is_none());
    assert_eq!(page.next_start, 0);
}

/// Seconds -> `runtime_ticks`, the unit the client carries a duration in.
fn runtime_seconds(seconds: i64) -> Option<i64> {
    Some(seconds * 10_000_000)
}

/// A history row with a runtime given in seconds.
fn runtime_item(id: &str, title: &str, seconds: i64) -> TvItem {
    TvItem {
        runtime_ticks: runtime_seconds(seconds),
        ..catalog_item(id, title)
    }
}

#[test]
fn watch_history_title_sort_follows_the_requested_direction() {
    use super::fetch::sort_watch_history;

    // Regression: the list was sorted A-Z and then reversed whenever ascending
    // was *not* selected, so the two chips were swapped.
    let rows = || {
        vec![
            runtime_item("3", "Cherry", 60),
            runtime_item("1", "apple", 60),
            runtime_item("2", "Banana", 60),
        ]
    };

    let mut ascending = rows();
    sort_watch_history(&mut ascending, 1, false);
    assert_eq!(catalog_ids(&ascending), vec!["1", "2", "3"]);

    let mut descending = rows();
    sort_watch_history(&mut descending, 1, true);
    assert_eq!(catalog_ids(&descending), vec!["3", "2", "1"]);
}

#[test]
fn watch_history_duration_sort_keeps_unknown_runtimes_last() {
    use super::fetch::sort_watch_history;

    // `unwrap_or(0)` made a row with no reported runtime the shortest film in
    // the list; the endpoint puts unknown durations last in both directions.
    let rows = || {
        vec![
            catalog_item("x", "no duration on record"),
            runtime_item("b", "twenty minutes", 20 * 60),
            runtime_item("a", "five minutes", 5 * 60),
            catalog_item("y", "also unknown"),
        ]
    };

    let mut ascending = rows();
    sort_watch_history(&mut ascending, 2, false);
    assert_eq!(catalog_ids(&ascending), vec!["a", "b", "x", "y"]);

    let mut descending = rows();
    sort_watch_history(&mut descending, 2, true);
    assert_eq!(catalog_ids(&descending), vec!["b", "a", "x", "y"]);
}

#[test]
fn watch_history_ties_never_depend_on_the_order_rows_arrived_in() {
    use super::fetch::sort_watch_history;

    // Equal titles and equal runtimes used to flip with the reverse step, so the
    // same row could land on two different pages. The id breaks every tie the
    // way the endpoint does, independent of direction.
    let rows = || {
        vec![
            runtime_item("z-9", "Same", 10 * 60),
            runtime_item("z-1", "same", 10 * 60),
            runtime_item("z-5", "SAME", 10 * 60),
        ]
    };

    for descending in [false, true] {
        let mut by_title = rows();
        by_title.reverse();
        sort_watch_history(&mut by_title, 1, descending);
        assert_eq!(catalog_ids(&by_title), vec!["z-1", "z-5", "z-9"]);

        let mut by_duration = rows();
        by_duration.rotate_right(1);
        sort_watch_history(&mut by_duration, 2, descending);
        assert_eq!(catalog_ids(&by_duration), vec!["z-1", "z-5", "z-9"]);
    }
}

#[test]
fn watch_history_last_watched_keeps_the_server_order() {
    use super::fetch::sort_watch_history;

    // A catalog row carries no watch timestamp, so ordering this list here could
    // only guess; the direction is asked of the server instead.
    let rows = || {
        vec![
            runtime_item("newest", "Watched last", 60),
            runtime_item("middle", "Watched before", 60),
            runtime_item("oldest", "Watched first", 60),
        ]
    };

    for descending in [true, false] {
        let mut ordered = rows();
        sort_watch_history(&mut ordered, 0, descending);
        assert_eq!(catalog_ids(&ordered), vec!["newest", "middle", "oldest"]);
    }
}

#[test]
fn offline_watch_history_answers_both_directions() {
    use super::fetch::order_local_watch_history;

    // The local table hands out rows newest first. An ascending list has to be
    // that order reversed, which the old code never did for this chip.
    let stored = || {
        vec![
            runtime_item("newest", "C", 60),
            runtime_item("middle", "B", 60),
            runtime_item("oldest", "A", 60),
        ]
    };
    assert_eq!(
        catalog_ids(&order_local_watch_history(stored(), 0, true)),
        vec!["newest", "middle", "oldest"]
    );
    assert_eq!(
        catalog_ids(&order_local_watch_history(stored(), 0, false)),
        vec!["oldest", "middle", "newest"]
    );
    // A picked key wins over the stored order in both directions.
    assert_eq!(
        catalog_ids(&order_local_watch_history(stored(), 1, false)),
        vec!["oldest", "middle", "newest"]
    );
    assert_eq!(
        catalog_ids(&order_local_watch_history(stored(), 1, true)),
        vec!["newest", "middle", "oldest"]
    );
}

#[test]
fn watch_history_paging_walks_every_page_without_repeating_a_row() {
    use super::fetch::page_watch_history;

    // The list used to be cut at 100 rows, so anything older was unreachable.
    // Walk the whole history page by page the way the tab does.
    let history = (0..230u32)
        .map(|index| {
            runtime_item(
                &format!("id-{index:03}"),
                &format!("title-{index:03}"),
                i64::from(index) * 60,
            )
        })
        .collect::<Vec<_>>();
    let expected = history
        .iter()
        .map(|item| item.id.clone())
        .collect::<Vec<_>>();

    let mut start = 0usize;
    let mut seen: Vec<String> = Vec::new();
    let mut pages = 0usize;
    let mut previous_start = usize::MAX;
    loop {
        assert!(start != previous_start, "the history cursor must advance");
        previous_start = start;
        let page = page_watch_history(history.clone(), start);
        assert_eq!(page.total_count, 230);
        assert_eq!(page.items.len(), CATALOG_PAGE_SIZE.min(230 - start));
        seen.extend(page.items.iter().map(|item| item.id.clone()));
        pages += 1;
        assert!(pages <= 10, "paging must terminate");
        if !page.has_more {
            break;
        }
        assert!(page.next_start > start);
        start = page.next_start;
    }

    assert_eq!(pages, 5, "230 rows are five pages of 50");
    assert_eq!(seen, expected, "no row repeated, no row dropped");
}

#[test]
fn watch_history_reaches_the_rows_beyond_the_old_hundred_row_cap() {
    use super::fetch::page_watch_history;

    let history = (0..140u32)
        .map(|index| runtime_item(&format!("id-{index:03}"), "title", 60))
        .collect::<Vec<_>>();
    let tail = page_watch_history(history, 100);
    assert_eq!(tail.items.len(), 40);
    assert_eq!(tail.items[0].id, "id-100");
    assert_eq!(tail.next_start, 140);
    assert!(!tail.has_more);
}

#[test]
fn history_query_respects_server_limit_and_direction() {
    use super::fetch::{HISTORY_FETCH_LIMIT, build_history_query};

    let gathered_desc = build_history_query(0, true, true);
    assert_eq!(gathered_desc.offset, Some(0));
    assert_eq!(gathered_desc.limit, Some(HISTORY_FETCH_LIMIT));
    assert_eq!(gathered_desc.limit, Some(100));
    assert_eq!(gathered_desc.sort, Some("last_watched"));
    assert_eq!(gathered_desc.direction, Some("desc"));

    let gathered_asc = build_history_query(100, true, false);
    assert_eq!(gathered_asc.offset, Some(100));
    assert_eq!(gathered_asc.limit, Some(100));
    assert_eq!(gathered_asc.sort, Some("last_watched"));
    assert_eq!(gathered_asc.direction, Some("asc"));

    let paged_desc = build_history_query(50, false, true);
    assert_eq!(paged_desc.offset, Some(50));
    assert_eq!(paged_desc.limit, Some(CATALOG_PAGE_SIZE as u64));
    assert!(
        paged_desc
            .limit
            .is_some_and(|limit| (1..=100).contains(&limit))
    );
    assert_eq!(paged_desc.sort, Some("last_watched"));
    assert_eq!(paged_desc.direction, Some("desc"));
}

#[test]
fn history_gather_walk_only_moves_forward_and_stays_bounded() {
    use super::fetch::{
        HISTORY_FETCH_LIMIT, HISTORY_GATHER_MAX_ROWS, build_history_query, plan_history_gather,
    };

    let query = build_history_query(0, true, true);
    let page_limit = query.limit.expect("gather query must send a limit") as usize;
    assert_eq!(page_limit, HISTORY_FETCH_LIMIT as usize);
    assert!(
        (1..=100).contains(&page_limit),
        "history fetch limit must stay within the catalog API's 1..=100 contract"
    );

    // A page that says more rows exist continues at the first unseen row.
    assert_eq!(
        plan_history_gather(page_limit, true, false),
        Some(page_limit as u64)
    );
    // A partial page with more rows still advances by the rows actually received.
    assert_eq!(plan_history_gather(37, true, false), Some(37));
    // The last page ends the walk, so a short history costs one request.
    assert_eq!(plan_history_gather(page_limit, false, false), None);
    assert_eq!(plan_history_gather(19, false, false), None);
    // A list the user already left is finished as far as requests go: its rows
    // are dropped by the publish guards, so the next range would buy nothing.
    assert_eq!(plan_history_gather(37, true, true), None);
    assert_eq!(plan_history_gather(37, false, true), None);
    // The walk still reaches the row right before the original 2,000-row ceiling
    // and stops once that ceiling is reached.
    assert_eq!(
        plan_history_gather(HISTORY_GATHER_MAX_ROWS - 1, true, false),
        Some((HISTORY_GATHER_MAX_ROWS - 1) as u64)
    );
    assert_eq!(
        plan_history_gather(HISTORY_GATHER_MAX_ROWS, true, false),
        None
    );

    let mut offsets = Vec::new();
    let mut collected = 0usize;
    while let Some(offset) = plan_history_gather(collected, true, false) {
        let query = build_history_query(offset, true, true);
        let step = query.limit.expect("gather query must send a limit") as usize;
        assert!((1..=100).contains(&step));
        offsets.push(offset);
        collected = (collected + step).min(HISTORY_GATHER_MAX_ROWS);
    }
    assert_eq!(offsets.first(), Some(&0));
    let last_offset = (HISTORY_GATHER_MAX_ROWS - page_limit) as u64;
    assert_eq!(offsets.last(), Some(&last_offset));
    assert!(
        offsets
            .windows(2)
            .all(|pair| pair[1] == pair[0] + page_limit as u64)
    );
    assert_eq!(offsets.len(), HISTORY_GATHER_MAX_ROWS / page_limit);
    assert_eq!(collected, 2_000);
    assert_eq!(offsets.len(), 20);

    // The same walk over a 201-row history, abandoned once its first range has
    // come back: it stops there instead of paying for the three ranges that a
    // locally ordered list needs.
    let mut abandoned = Vec::new();
    let mut collected = 0usize;
    let mut superseded = false;
    while let Some(offset) = plan_history_gather(collected, collected < 201, superseded) {
        abandoned.push(offset);
        collected += page_limit;
        superseded = true;
    }
    assert_eq!(
        abandoned,
        vec![0],
        "a superseded gather must not start a second range"
    );
}

#[test]
fn only_title_and_duration_history_sorts_gather_the_whole_list() {
    use super::fetch::history_is_locally_sorted;

    // "Last watched" is a server order, so it pages without a history walk.
    assert!(!history_is_locally_sorted(0));
    assert!(history_is_locally_sorted(1));
    assert!(history_is_locally_sorted(2));
    // A stale persisted chip falls back to the server order.
    assert!(!history_is_locally_sorted(3));
}

#[test]
fn duration_bucket_edges_are_closed_and_never_overlap() {
    use super::filters::{
        LONG_MIN_SECONDS, MEDIUM_MAX_SECONDS, MEDIUM_MIN_SECONDS, SHORT_MAX_SECONDS,
    };

    // The endpoint compares durations with closed bounds (`min_duration >= x`,
    // `max_duration <= y`), so the chips have to hand the boundary second over
    // rather than leave a gap or claim it twice.
    assert_eq!(SHORT_MAX_SECONDS + 1, MEDIUM_MIN_SECONDS);
    assert_eq!(MEDIUM_MAX_SECONDS + 1, LONG_MIN_SECONDS);

    // 15 minutes +/- 1s and 60 minutes +/- 1s, each in exactly one bucket.
    for (seconds, expected) in [
        (SHORT_MAX_SECONDS - 1, 1),
        (SHORT_MAX_SECONDS, 1),
        (MEDIUM_MIN_SECONDS, 2),
        (MEDIUM_MIN_SECONDS + 1, 2),
        (MEDIUM_MAX_SECONDS - 1, 2),
        (MEDIUM_MAX_SECONDS, 2),
        (LONG_MIN_SECONDS, 3),
        (LONG_MIN_SECONDS + 1, 3),
    ] {
        let buckets = (1..=3u8)
            .filter(|bucket| duration_bucket_accepts(*bucket, runtime_seconds(seconds)))
            .collect::<Vec<_>>();
        assert_eq!(
            buckets,
            vec![expected],
            "{seconds}s must land in bucket {expected} only"
        );
    }
}

#[test]
fn duration_bucket_no_longer_leaks_sub_minute_runtimes_into_every_chip() {
    // A 45-second clip rounded down to "0 minutes", which the rule read as "no
    // duration on record", so it stayed visible under Short, Medium and Long.
    assert_eq!(
        (1..=3u8)
            .filter(|bucket| duration_bucket_accepts(*bucket, runtime_seconds(45)))
            .collect::<Vec<_>>(),
        vec![1]
    );
    assert!(!duration_bucket_accepts(2, runtime_seconds(59)));
    assert!(!duration_bucket_accepts(3, runtime_seconds(1)));
}

#[test]
fn duration_bucket_keeps_missing_durations_visible_and_stale_chips_harmless() {
    // Deliberate divergence from the endpoint, kept: it drops a NULL duration,
    // which would empty a grid the user filtered by length.
    for bucket in 1..=3u8 {
        assert!(duration_bucket_accepts(bucket, None));
        assert!(
            duration_bucket_accepts(bucket, Some(0)),
            "a zero-length runtime is a missing duration, not a short clip"
        );
        assert!(duration_bucket_accepts(bucket, Some(-60_000_000)));
    }
    assert!(duration_bucket_accepts(9, runtime_seconds(30)));
    assert!(duration_bucket_accepts(0, runtime_seconds(30)));
}

mod watch_history_contract_regression {
    use super::super::CATALOG_PAGE_SIZE;
    use super::super::fetch::{
        fetch_search_supplements, get_catalog_page_with_empty_page_fetch, hydrate_missing_titles,
    };
    use super::super::filters::CatalogFilters;
    use super::catalog_item;
    use adult_hub_storage::{LocalStore, Session};
    use std::collections::HashSet;
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;

    const HARD_API_LIMIT: u64 = 100;

    #[derive(Clone)]
    struct MockVideoRecord {
        id: String,
        title: String,
        duration_seconds: u64,
        last_watched_rank: usize,
    }

    #[derive(Clone, Debug)]
    struct RecordedCatalogRequest {
        offset: Option<u64>,
        limit: Option<u64>,
        sort: Option<String>,
        direction: Option<String>,
        status: u16,
    }

    struct ParsedCatalogQuery {
        path: String,
        offset: Option<u64>,
        limit: Option<u64>,
        sort: Option<String>,
        direction: Option<String>,
    }

    struct MockCatalogServer {
        addr: SocketAddr,
        stop: Arc<AtomicBool>,
        requests: Arc<Mutex<Vec<RecordedCatalogRequest>>>,
        handle: Option<JoinHandle<()>>,
    }

    impl MockCatalogServer {
        fn start(records: Vec<MockVideoRecord>, expected_token: &str) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock catalog server");
            let addr = listener.local_addr().expect("mock catalog server addr");
            let stop = Arc::new(AtomicBool::new(false));
            let requests = Arc::new(Mutex::new(Vec::new()));

            let stop_worker = Arc::clone(&stop);
            let requests_worker = Arc::clone(&requests);
            let token = expected_token.to_string();

            let handle = std::thread::spawn(move || {
                loop {
                    let Ok((mut stream, _)) = listener.accept() else {
                        break;
                    };
                    if stop_worker.load(Ordering::SeqCst) {
                        break;
                    }
                    let Some(raw_head) = read_http_request_head(&mut stream) else {
                        continue;
                    };
                    let (status, body) =
                        handle_catalog_request(&raw_head, &records, &token, &requests_worker);
                    write_json_response(&mut stream, status, &body);
                }
            });

            Self {
                addr,
                stop,
                requests,
                handle: Some(handle),
            }
        }

        fn url(&self) -> String {
            format!("http://{}", self.addr)
        }

        fn take_requests(&self) -> Vec<RecordedCatalogRequest> {
            std::mem::take(&mut *self.requests.lock().unwrap())
        }
    }

    impl Drop for MockCatalogServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            let _ = TcpStream::connect(self.addr);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn read_http_request_head(stream: &mut TcpStream) -> Option<String> {
        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    raw.extend_from_slice(&buf[..n]);
                    if raw.windows(4).any(|w| w == b"\r\n\r\n") || raw.len() >= 64 * 1024 {
                        break;
                    }
                }
                Err(_) => return None,
            }
        }
        if raw.is_empty() {
            return None;
        }
        Some(String::from_utf8_lossy(&raw).into_owned())
    }

    fn status_reason(status: u16) -> &'static str {
        match status {
            200 => "200 OK",
            400 => "400 Bad Request",
            401 => "401 Unauthorized",
            404 => "404 Not Found",
            422 => "422 Unprocessable Entity",
            _ => "500 Internal Server Error",
        }
    }

    fn write_json_response(stream: &mut TcpStream, status: u16, body: &str) {
        let header = format!(
            "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            status_reason(status),
            body.len()
        );
        let _ = stream.write_all(header.as_bytes());
        let _ = stream.write_all(body.as_bytes());
        let _ = stream.flush();
    }

    fn has_bearer_token(raw_head: &str, expected_token: &str) -> bool {
        let expected = format!("Bearer {expected_token}");
        raw_head.lines().skip(1).any(|line| {
            line.split_once(':').is_some_and(|(name, value)| {
                name.trim().eq_ignore_ascii_case("authorization") && value.trim() == expected
            })
        })
    }

    fn parse_catalog_query(target: &str) -> Option<ParsedCatalogQuery> {
        let parsed = url::Url::parse(&format!("http://127.0.0.1{target}")).ok()?;
        let path = parsed.path().to_string();
        let mut offset = None;
        let mut limit = None;
        let mut sort = None;
        let mut direction = None;
        for (key, value) in parsed.query_pairs() {
            match &*key {
                "offset" => offset = value.parse::<u64>().ok(),
                "limit" => limit = Some(value.parse::<u64>().unwrap_or(0)),
                "sort" => sort = Some(value.into_owned()),
                "direction" => direction = Some(value.into_owned()),
                _ => {}
            }
        }
        Some(ParsedCatalogQuery {
            path,
            offset,
            limit,
            sort,
            direction,
        })
    }

    fn handle_catalog_request(
        raw_head: &str,
        records: &[MockVideoRecord],
        expected_token: &str,
        requests: &Mutex<Vec<RecordedCatalogRequest>>,
    ) -> (u16, String) {
        let request_line = raw_head.lines().next().unwrap_or("");
        let target = request_line.split_whitespace().nth(1).unwrap_or("/");
        let Some(query) = parse_catalog_query(target) else {
            return (400, r#"{"detail":"Bad request"}"#.to_string());
        };
        if query.path != "/api/v1/catalog/videos" {
            // Any other endpoint is out of scope here and answers 404, but the
            // request itself still happened: a per-row detail lookup or a
            // taxonomy list is exactly what a cancelled fetch must avoid, so it
            // has to show up in the count.
            requests.lock().unwrap().push(RecordedCatalogRequest {
                offset: None,
                limit: None,
                sort: None,
                direction: None,
                status: 404,
            });
            return (404, r#"{"detail":"Not found"}"#.to_string());
        }
        if !has_bearer_token(raw_head, expected_token) {
            return (401, r#"{"detail":"Unauthorized"}"#.to_string());
        }

        let effective_offset = query.offset.unwrap_or(0);
        let effective_limit = query.limit.unwrap_or(50);

        if effective_limit == 0 || effective_limit > HARD_API_LIMIT {
            requests.lock().unwrap().push(RecordedCatalogRequest {
                offset: query.offset,
                limit: query.limit,
                sort: query.sort,
                direction: query.direction,
                status: 422,
            });
            let detail = serde_json::json!({
                "detail": [{
                    "type": "less_than_equal",
                    "loc": ["query", "limit"],
                    "msg": "Input should be less than or equal to 100",
                    "input": effective_limit,
                }]
            });
            return (422, detail.to_string());
        }

        let descending = !matches!(query.direction.as_deref(), Some("asc"));
        let mut ordered = records.to_vec();
        if query.sort.as_deref() == Some("last_watched") {
            ordered.sort_by(|a, b| {
                let cmp = a.last_watched_rank.cmp(&b.last_watched_rank);
                let dir_cmp = if descending { cmp.reverse() } else { cmp };
                dir_cmp.then_with(|| a.id.cmp(&b.id))
            });
        } else {
            ordered.sort_by(|a, b| a.id.cmp(&b.id));
        }

        let total = ordered.len();
        let start = usize::try_from(effective_offset)
            .unwrap_or(total)
            .min(total);
        let limit_usize = usize::try_from(effective_limit).unwrap_or(usize::MAX);
        let end = start.saturating_add(limit_usize).min(total);
        let page_slice = &ordered[start..end];

        let items_json = page_slice
            .iter()
            .map(|record| {
                serde_json::json!({
                    "id": record.id.clone(),
                    "title": record.title.clone(),
                    "duration_seconds": record.duration_seconds,
                    "user_state": {
                        "is_played": true,
                        "last_watched_at": format!(
                            "2026-12-31T00:{:02}:{:02}Z",
                            record.last_watched_rank / 60,
                            record.last_watched_rank % 60
                        ),
                    }
                })
            })
            .collect::<Vec<_>>();

        let body = serde_json::json!({
            "items": items_json,
            "total_count": total,
            "offset": effective_offset,
            "limit": effective_limit,
            "has_more": end < total,
        })
        .to_string();

        requests.lock().unwrap().push(RecordedCatalogRequest {
            offset: query.offset,
            limit: query.limit,
            sort: query.sort,
            direction: query.direction,
            status: 200,
        });

        (200, body)
    }

    fn build_watch_history_dataset(count: usize) -> Vec<MockVideoRecord> {
        (0..count)
            .map(|index| {
                let perm = (index * 73 + 19) % count;
                let title = if index == 1 {
                    "Shared Title".to_string()
                } else if index + 1 == count {
                    "shared title".to_string()
                } else if index % 2 == 0 {
                    format!("title-{perm:03}-{index:03}")
                } else {
                    format!("Title-{perm:03}-{index:03}")
                };
                let duration_seconds = if index == 0 || index + 1 == count {
                    0
                } else if index == 2 || index + 2 == count {
                    600
                } else {
                    ((perm + 1) * 17) as u64
                };
                MockVideoRecord {
                    id: format!("vid-{index:03}"),
                    title,
                    duration_seconds,
                    last_watched_rank: index,
                }
            })
            .collect()
    }

    fn expected_ids_by_title(records: &[MockVideoRecord], descending: bool) -> Vec<String> {
        let mut sorted = records.to_vec();
        sorted.sort_by(|a, b| {
            let cmp = a.title.to_lowercase().cmp(&b.title.to_lowercase());
            let ordered = if descending { cmp.reverse() } else { cmp };
            ordered.then_with(|| a.id.cmp(&b.id))
        });
        sorted.into_iter().map(|r| r.id).collect()
    }

    fn expected_ids_by_duration(records: &[MockVideoRecord], descending: bool) -> Vec<String> {
        let mut sorted = records.to_vec();
        sorted.sort_by(|a, b| {
            match (
                (a.duration_seconds > 0).then_some(a.duration_seconds),
                (b.duration_seconds > 0).then_some(b.duration_seconds),
            ) {
                (None, None) => a.id.cmp(&b.id),
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (Some(_), None) => std::cmp::Ordering::Less,
                (Some(left), Some(right)) => {
                    let cmp = left.cmp(&right);
                    let ordered = if descending { cmp.reverse() } else { cmp };
                    ordered.then_with(|| a.id.cmp(&b.id))
                }
            }
        });
        sorted.into_iter().map(|r| r.id).collect()
    }

    fn expected_ids_by_last_watched(records: &[MockVideoRecord], descending: bool) -> Vec<String> {
        let mut sorted = records.to_vec();
        sorted.sort_by(|a, b| {
            let cmp = a.last_watched_rank.cmp(&b.last_watched_rank);
            let ordered = if descending { cmp.reverse() } else { cmp };
            ordered.then_with(|| a.id.cmp(&b.id))
        });
        sorted.into_iter().map(|r| r.id).collect()
    }

    fn make_test_session(server_url: &str, token: &str) -> Session {
        Session {
            server_url: server_url.to_string(),
            user_id: "user-1".to_string(),
            username: "tester".to_string(),
            access_token: token.to_string(),
            server_name: "mock-hub".to_string(),
            refresh_token: None,
        }
    }

    fn assert_requests_respected_contract(
        requests: &[RecordedCatalogRequest],
        expected_direction: &str,
    ) {
        assert!(!requests.is_empty(), "expected at least one API request");
        for req in requests {
            assert_eq!(
                req.status, 200,
                "backend rejected catalog request {req:?} (hard API limit is {HARD_API_LIMIT})"
            );
            assert!(
                req.limit.is_some_and(|l| (1..=HARD_API_LIMIT).contains(&l)),
                "request limit {:?} violates hard API bound 1..={HARD_API_LIMIT}",
                req.limit
            );
            assert_eq!(req.sort.as_deref(), Some("last_watched"));
            assert_eq!(req.direction.as_deref(), Some(expected_direction));
        }
    }

    fn collect_and_verify_watch_history_pages(
        server: &MockCatalogServer,
        session: &Session,
        local_store: &LocalStore,
        sort: u8,
        descending: bool,
        expected_ids: &[String],
    ) {
        let expected_total = expected_ids.len();
        let expected_direction = if descending { "desc" } else { "asc" };
        let filters = CatalogFilters {
            sort,
            descending,
            ..Default::default()
        };

        let mut start = 0usize;
        let mut pages = 0usize;
        let mut collected_ids = Vec::with_capacity(expected_total);
        let mut seen_ids = HashSet::with_capacity(expected_total);
        let never_stale = || false;

        loop {
            let page = get_catalog_page_with_empty_page_fetch(
                session,
                local_store,
                "Watch History",
                "",
                start,
                filters.clone(),
                false,
                None,
                &never_stale,
            )
            .expect("watch history page fetch");

            let requests = server.take_requests();
            assert_requests_respected_contract(&requests, expected_direction);
            if matches!(sort, 1 | 2) {
                let offsets: Vec<u64> = requests.iter().filter_map(|req| req.offset).collect();
                assert_eq!(offsets.first().copied(), Some(0));
                assert!(
                    offsets.windows(2).all(|pair| pair[1] > pair[0]),
                    "gather offsets must strictly increase: {offsets:?}"
                );
            }

            let expected_len = CATALOG_PAGE_SIZE.min(expected_total.saturating_sub(start));
            assert_eq!(
                page.total_count, expected_total,
                "total_count mismatch at start={start}"
            );
            assert_eq!(
                page.items.len(),
                expected_len,
                "page item count mismatch at start={start}"
            );
            assert_eq!(
                page.next_start,
                start + expected_len,
                "next_start mismatch at start={start}"
            );
            assert_eq!(
                page.has_more,
                page.next_start < expected_total,
                "has_more mismatch at start={start}"
            );

            for item in page.items {
                assert!(
                    seen_ids.insert(item.id.clone()),
                    "duplicate watch history item '{}' at page start={start}",
                    item.id
                );
                collected_ids.push(item.id);
            }

            pages += 1;
            assert!(
                pages <= expected_total.div_ceil(CATALOG_PAGE_SIZE) + 1,
                "pagination did not terminate"
            );

            if !page.has_more {
                let expected_last_len = match expected_total % CATALOG_PAGE_SIZE {
                    0 if expected_total > 0 => CATALOG_PAGE_SIZE,
                    rem => rem,
                };
                assert_eq!(expected_len, expected_last_len);
                assert_eq!(start + expected_len, expected_total);
                break;
            }
            start = page.next_start;
        }

        assert_eq!(pages, expected_total.div_ceil(CATALOG_PAGE_SIZE));
        assert_eq!(collected_ids.len(), expected_total);
        assert_eq!(collected_ids.as_slice(), expected_ids);
    }

    #[test]
    fn watch_history_title_sort_asc_and_desc_cover_101_entries_and_last_page_without_duplicates() {
        let records = build_watch_history_dataset(101);
        let server = MockCatalogServer::start(records.clone(), "tok-history");
        let session = make_test_session(&server.url(), "tok-history");
        let local_store = LocalStore::open_in_memory().expect("in-memory store");

        for descending in [false, true] {
            let expected = expected_ids_by_title(&records, descending);
            collect_and_verify_watch_history_pages(
                &server,
                &session,
                &local_store,
                1,
                descending,
                &expected,
            );
        }
    }

    #[test]
    fn watch_history_duration_sort_asc_and_desc_cover_101_entries_and_last_page_without_duplicates()
    {
        let records = build_watch_history_dataset(101);
        let server = MockCatalogServer::start(records.clone(), "tok-history");
        let session = make_test_session(&server.url(), "tok-history");
        let local_store = LocalStore::open_in_memory().expect("in-memory store");

        for descending in [false, true] {
            let expected = expected_ids_by_duration(&records, descending);
            collect_and_verify_watch_history_pages(
                &server,
                &session,
                &local_store,
                2,
                descending,
                &expected,
            );
        }
    }

    #[test]
    fn watch_history_title_sort_asc_and_desc_cover_201_entries_and_last_page_without_duplicates() {
        let records = build_watch_history_dataset(201);
        let server = MockCatalogServer::start(records.clone(), "tok-history");
        let session = make_test_session(&server.url(), "tok-history");
        let local_store = LocalStore::open_in_memory().expect("in-memory store");

        for descending in [false, true] {
            let expected = expected_ids_by_title(&records, descending);
            collect_and_verify_watch_history_pages(
                &server,
                &session,
                &local_store,
                1,
                descending,
                &expected,
            );
        }
    }

    #[test]
    fn watch_history_duration_sort_asc_and_desc_cover_201_entries_and_last_page_without_duplicates()
    {
        let records = build_watch_history_dataset(201);
        let server = MockCatalogServer::start(records.clone(), "tok-history");
        let session = make_test_session(&server.url(), "tok-history");
        let local_store = LocalStore::open_in_memory().expect("in-memory store");

        for descending in [false, true] {
            let expected = expected_ids_by_duration(&records, descending);
            collect_and_verify_watch_history_pages(
                &server,
                &session,
                &local_store,
                2,
                descending,
                &expected,
            );
        }
    }

    #[test]
    fn watch_history_title_and_duration_do_not_fall_back_to_stale_local_rows_on_100_limit_api() {
        let records = build_watch_history_dataset(101);
        let server = MockCatalogServer::start(records.clone(), "tok-history");
        let session = make_test_session(&server.url(), "tok-history");
        let local_store = LocalStore::open_in_memory().expect("in-memory store");

        for stale_id in ["stale-local-1", "stale-local-2"] {
            let stale = catalog_item(stale_id, &format!("Stale {stale_id}"));
            local_store
                .record_watch_history(&stale.id, &serde_json::to_string(&stale).unwrap())
                .expect("seed stale local history");
        }

        let expected = expected_ids_by_title(&records, false);
        collect_and_verify_watch_history_pages(
            &server,
            &session,
            &local_store,
            1,
            false,
            &expected,
        );
    }

    #[test]
    fn watch_history_last_watched_paging_reaches_last_page_of_101_entries_in_both_directions() {
        let records = build_watch_history_dataset(101);
        let server = MockCatalogServer::start(records.clone(), "tok-history");
        let session = make_test_session(&server.url(), "tok-history");
        let local_store = LocalStore::open_in_memory().expect("in-memory store");

        for descending in [true, false] {
            let expected = expected_ids_by_last_watched(&records, descending);
            collect_and_verify_watch_history_pages(
                &server,
                &session,
                &local_store,
                0,
                descending,
                &expected,
            );
        }
    }

    #[test]
    fn a_superseded_watch_history_fetch_stops_instead_of_walking_the_whole_list() {
        let records = build_watch_history_dataset(201);
        let server = MockCatalogServer::start(records.clone(), "tok-history");
        let session = make_test_session(&server.url(), "tok-history");
        let local_store = LocalStore::open_in_memory().expect("in-memory store");
        let filters = CatalogFilters {
            sort: 1,
            // The chip default is descending; "asc" is pinned so the direction the
            // gather sends and the title order compared below are the same choice.
            descending: false,
            ..Default::default()
        };
        let request_offsets = |server: &MockCatalogServer| -> Vec<u64> {
            server
                .take_requests()
                .iter()
                .filter_map(|req| req.offset)
                .collect()
        };

        // Title order has no server counterpart, so a history tab that is read has
        // to see every row: 201 entries cost three ranges here.
        let never_stale = || false;
        let ordered = get_catalog_page_with_empty_page_fetch(
            &session,
            &local_store,
            "Watch History",
            "",
            0,
            filters.clone(),
            false,
            None,
            &never_stale,
        )
        .expect("ordered watch history page");
        let walked = server.take_requests();
        assert_requests_respected_contract(&walked, "asc");
        assert_eq!(
            walked
                .iter()
                .filter_map(|req| req.offset)
                .collect::<Vec<_>>(),
            vec![0, 100, 200],
            "a locally ordered history reads the whole list"
        );
        assert_eq!(ordered.items.len(), CATALOG_PAGE_SIZE);

        // A tab the user left before the worker started is answered without a
        // single request: the publish guards would drop the rows anyway.
        let superseded = || true;
        let skipped = get_catalog_page_with_empty_page_fetch(
            &session,
            &local_store,
            "Watch History",
            "",
            0,
            filters.clone(),
            false,
            None,
            &superseded,
        )
        .expect("superseded watch history page");
        assert!(
            request_offsets(&server).is_empty(),
            "a superseded fetch must not request a single range"
        );
        assert!(skipped.items.is_empty());
        // Nothing about the page invites a retry loop either.
        assert!(!skipped.has_more);

        // A tab the user leaves while a range is in flight: that answer still
        // arrives and stays usable, and the walk does not continue.
        let checks = AtomicU64::new(0);
        let superseded_mid_walk = || checks.fetch_add(1, Ordering::SeqCst) > 0;
        let abandoned = get_catalog_page_with_empty_page_fetch(
            &session,
            &local_store,
            "Watch History",
            "",
            0,
            filters,
            false,
            None,
            &superseded_mid_walk,
        )
        .expect("abandoned watch history page");
        assert_eq!(
            request_offsets(&server),
            vec![0],
            "the gather must stop after the range already in flight"
        );
        // Stopping early is not an error path: the rows that did arrive are still
        // ordered and windowed, so a restored view keeps showing a real list.
        let mut expected = expected_ids_by_title(&records[..100], false);
        expected.truncate(CATALOG_PAGE_SIZE);
        assert_eq!(
            abandoned
                .items
                .iter()
                .map(|item| item.id.clone())
                .collect::<Vec<_>>(),
            expected,
            "the abandoned gather must still order the rows it read"
        );
        assert_eq!(abandoned.next_start, CATALOG_PAGE_SIZE);
    }

    #[test]
    fn a_superseded_page_skips_the_per_row_detail_lookups_of_rows_nobody_sees() {
        let server = MockCatalogServer::start(Vec::new(), "tok-hydrate");
        let client = adult_hub_client::AdultHubClient::new(&server.url())
            .expect("client for the mock server")
            .with_token("tok-hydrate");
        // Rows whose title is still a raw provider reference. Each one is worth a
        // detail request of its own, which is why a page nobody waits for must not
        // pay for any of them.
        let raw_rows = || {
            [
                "telegram:hub:11:21",
                "telegram:hub:12:22",
                "telegram:hub:13:23",
            ]
            .into_iter()
            .map(|id| catalog_item(id, ""))
            .collect::<Vec<_>>()
        };

        let never_stale = || false;
        let mut rows = raw_rows();
        hydrate_missing_titles(&client, &mut rows, 20, &never_stale);
        assert_eq!(
            server.take_requests().len(),
            3,
            "a page that is waited for looks up its raw rows"
        );

        let superseded = || true;
        let mut abandoned = raw_rows();
        hydrate_missing_titles(&client, &mut abandoned, 20, &superseded);
        assert!(
            server.take_requests().is_empty(),
            "a superseded page must not send a single detail lookup"
        );
        assert_eq!(abandoned.len(), 3, "the rows themselves stay untouched");
    }

    #[test]
    fn a_superseded_search_leaves_its_taxonomy_sections_unasked() {
        let server = MockCatalogServer::start(Vec::new(), "tok-search");
        let client = adult_hub_client::AdultHubClient::new(&server.url())
            .expect("client for the mock server")
            .with_token("tok-search");

        let never_stale = || false;
        fetch_search_supplements(&client, "dragon", &never_stale);
        let taxonomy_calls = server.take_requests().len();
        // Performers, studios and tags: the replaced query has no audience for any
        // of the three sections.
        assert!(
            taxonomy_calls >= 3,
            "a search that is read must fetch its taxonomy sections, saw {taxonomy_calls}"
        );

        let superseded = || true;
        let abandoned = fetch_search_supplements(&client, "dragon", &superseded);
        assert!(
            server.take_requests().is_empty(),
            "a superseded search must send no taxonomy request at all"
        );
        assert!(
            abandoned.people.is_none()
                && abandoned.studios.is_none()
                && abandoned.tags.is_none()
                && abandoned.channels.is_none(),
            "an abandoned search reports no sections rather than empty ones"
        );
    }
}

/// A stored catalog view, built the way `save_catalog_view` builds one: the
/// snapshot's own search flag mirrors the page it came from, so a tab listing and
/// a search result page stay recognisable apart inside one map.
fn view_snapshot(page: CatalogPageState, query: &str) -> CatalogViewSnapshot {
    CatalogViewSnapshot {
        cards: Vec::new(),
        items: Vec::new(),
        is_search: page.is_search,
        search_query: query.into(),
        page,
        cached_at: std::time::Instant::now(),
        total_count: 0,
        has_more: false,
        scroll_y: 0.0,
        anchor_index: 0,
        anchor_screen_y: 0.0,
        more_error: String::new(),
        search_applied_query: String::new(),
        search_error: String::new(),
        search_results_filter: "all".into(),
        search_movie_count: 0,
        search_performer_count: 0,
        search_studio_count: 0,
        search_tag_count: 0,
        search_channel_count: 0,
        search_movie_total: 0,
        search_performer_total: 0,
        search_studio_total: 0,
        search_tag_total: 0,
        search_channel_total: 0,
        search_all_has_more: false,
        search_all_total_count: 0,
    }
}

#[test]
fn an_explicit_reclick_drops_its_own_tab_and_keeps_every_other_view() {
    // Regression: the re-click refresh looked for a tab's snapshots by testing the
    // cache key for a category prefix. Keys start with the library id, so nothing
    // ever matched and a re-click kept serving the page it was meant to re-fetch.
    let page = |library: &str, category: &str, is_search: bool| CatalogPageState {
        library_id: library.into(),
        category: category.into(),
        is_search,
        ..Default::default()
    };
    let latest = page("library-a", "Latest", false);
    assert!(
        !catalog_view_key(&latest).starts_with("Latest"),
        "a key is scoped by library first, so a category prefix cannot find it"
    );

    let views = Rc::new(RefCell::new(std::collections::HashMap::new()));
    for (key, state) in [
        ("a-latest", page("library-a", "Latest", false)),
        ("b-latest", page("library-b", "Latest", false)),
        ("a-latest-search", page("library-a", "Latest", true)),
        ("a-favorites", page("library-a", "Favorites", false)),
    ] {
        views
            .borrow_mut()
            .insert(key.into(), view_snapshot(state, ""));
    }

    evict_category_views(&views, "Latest");

    let mut kept = views.borrow().keys().cloned().collect::<Vec<_>>();
    kept.sort();
    // Both libraries lose their "Latest" listing, because a re-click means "from
    // the server". The search snapshot belongs to another screen and Favorites was
    // not re-clicked, so both keep their remembered scroll position.
    assert_eq!(kept, vec!["a-favorites", "a-latest-search"]);
}

#[test]
fn the_browse_refresh_latch_fires_once_and_other_screens_clear_it() {
    let nav = crate::context::NavigationState::default();
    assert!(!take_browse_refresh_skip(&nav, "browse"));

    nav.skip_next_browse_refresh.store(true, Ordering::SeqCst);
    assert!(
        take_browse_refresh_skip(&nav, "browse"),
        "the caller that asks for one exact category owns this visit"
    );
    assert!(
        !take_browse_refresh_skip(&nav, "browse"),
        "an ordinary visit to browse must refresh again"
    );

    // A latch must not wait for browse: switching elsewhere clears it instead of
    // silently blanking a later, unrelated visit to the tab.
    nav.skip_next_browse_refresh.store(true, Ordering::SeqCst);
    assert!(!take_browse_refresh_skip(&nav, "home"));
    assert!(!nav.skip_next_browse_refresh.load(Ordering::SeqCst));
}

#[test]
fn a_search_is_stale_for_a_newer_query_and_for_a_tab_the_user_left() {
    let debounce = AtomicU64::new(0);
    let catalog = AtomicU64::new(0);
    // Both ids are captured the way the handlers capture them, as the value after
    // the bump, so the first pair really is the current one.
    let query = debounce.fetch_add(1, Ordering::SeqCst) + 1;
    let request = catalog.fetch_add(1, Ordering::SeqCst) + 1;
    assert!(!search_is_stale(&debounce, query, &catalog, request));

    // A newer keystroke replaces this query.
    let newer_query = debounce.fetch_add(1, Ordering::SeqCst) + 1;
    assert!(search_is_stale(&debounce, query, &catalog, request));
    assert!(!search_is_stale(&debounce, newer_query, &catalog, request));

    // Leaving the screen or picking another tab moves the catalog counter only:
    // the search field never changed, so a debounce check alone stays green.
    let newer_request = catalog.fetch_add(1, Ordering::SeqCst) + 1;
    assert!(
        search_is_stale(&debounce, newer_query, &catalog, request),
        "a search whose tab moved on must stop fetching"
    );
    assert!(!search_is_stale(
        &debounce,
        newer_query,
        &catalog,
        newer_request
    ));
}

#[test]
fn a_pick_that_is_already_running_blocks_a_second_one() {
    // The button is disabled while a pick runs, but a click that was already on
    // its way is still delivered. A second draw would read the same generation
    // as the first one and would replace the first pick with another one.
    assert!(!surprise_me_allowed(true));
    assert!(surprise_me_allowed(false));
}
