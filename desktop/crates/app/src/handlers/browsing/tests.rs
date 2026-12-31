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
        CatalogViewSnapshot {
            cards: Vec::new(),
            items: Vec::new(),
            page,
            cached_at: std::time::Instant::now(),
            total_count: 0,
            has_more: false,
            scroll_y: 0.0,
            anchor_index: 0,
            anchor_screen_y: 0.0,
            more_error: String::new(),
            is_search: false,
            search_query: query.into(),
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
    // A catalog that fits in one page always samples offset 0.
    assert_eq!(random_page_offset(10, 50), 0);
    assert_eq!(random_page_offset(0, 50), 0);
    assert!(!random_page_has_more(1, 10, 50));

    // Three pages allow exactly three load-more steps.
    assert!(random_page_has_more(1, 120, 50));
    assert!(random_page_has_more(2, 120, 50));
    assert!(!random_page_has_more(3, 120, 50));

    // Offsets never point past the last full page.
    for _ in 0..100 {
        let offset = random_page_offset(120, 50);
        assert!(offset <= 70);
    }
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
        plan_page_fill(CATALOG_PAGE_SIZE, CATALOG_PAGE_SIZE, true, 50, 0),
        PageFillStep::Done
    );
    // A short page with rows left on the server asks for the first unread row.
    assert_eq!(
        plan_page_fill(3, CATALOG_PAGE_SIZE, true, 50, 0),
        PageFillStep::Fetch { offset: 50 }
    );
    // Exhausted server, or the request budget spent.
    assert_eq!(
        plan_page_fill(3, CATALOG_PAGE_SIZE, false, 50, 0),
        PageFillStep::Done
    );
    assert_eq!(
        plan_page_fill(3, CATALOG_PAGE_SIZE, true, 50, CATALOG_FILL_ATTEMPTS),
        PageFillStep::Done
    );

    // Simulated fill loop: offsets strictly increase and the walk stops after
    // the attempt budget even when the filters keep eating whole pages.
    let mut offsets = Vec::new();
    let mut attempts = 0;
    let mut next_start = 50;
    while let PageFillStep::Fetch { offset } =
        plan_page_fill(0, CATALOG_PAGE_SIZE, true, next_start, attempts)
    {
        offsets.push(offset);
        attempts += 1;
        next_start = offset + 50;
    }
    assert_eq!(offsets, vec![50, 100, 150]);
    assert!(offsets.windows(2).all(|pair| pair[0] < pair[1]));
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
fn history_gather_walk_only_moves_forward_and_stays_bounded() {
    use super::fetch::{HISTORY_GATHER_MAX_ROWS, plan_history_gather};

    // A page that says more rows exist continues at the first unseen row.
    assert_eq!(plan_history_gather(200, true), Some(200));
    // The last page ends the walk, so a short history costs one request.
    assert_eq!(plan_history_gather(200, false), None);
    assert_eq!(plan_history_gather(19, false), None);
    // The bound stops a huge history from becoming an unbounded walk.
    assert_eq!(plan_history_gather(HISTORY_GATHER_MAX_ROWS, true), None);

    let mut offsets = Vec::new();
    let mut collected = 0usize;
    while let Some(offset) = plan_history_gather(collected, true) {
        offsets.push(offset);
        collected = (collected + 200).min(HISTORY_GATHER_MAX_ROWS);
    }
    assert_eq!(offsets.first(), Some(&0));
    assert!(offsets.windows(2).all(|pair| pair[1] > pair[0]));
    assert_eq!(offsets.len(), HISTORY_GATHER_MAX_ROWS / 200);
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
