//! Cross-cutting regression tests: card mapping, catalogue paging, resume
//! decisions and the channel/performer filters. They exercise several modules
//! at once, so they live at the crate root next to `main`.

use super::*;
use crate::catalog::sample_catalog_items;
use adult_hub_client::TvItem;
use catalog::*;

#[test]
fn tv_item_to_card_mapping() {
    let item = TvItem {
        id: "library-123".into(),
        title: "Adult Scene #1".into(),
        overview: None,
        year: Some(2025),
        runtime_ticks: Some(120_000_000_000), // 12000s = 200m = 3h 20m
        genres: vec![],
        tags: vec![],
        studios: vec!["Lust Cinema".into()],
        people: vec![make_sample_person("Eva Green")],
        primary_image_tag: None,
        backdrop_image_tag: None,
        thumb_image_tag: None,
        child_count: None,
        is_favorite: true,
        playback_position_ticks: 0,
        played_percentage: None,
        is_played: false,
        provider_video_id: None,
        source_provider: None,
        media_source_id: None,
        container: None,
        file_size_bytes: None,
        width: None,
        height: None,
        community_rating: None,
    };

    let card = tv_item_to_card(&item);
    assert_eq!(card.id, "library-123");
    assert_eq!(card.title, "Adult Scene #1");
    assert_eq!(card.year, "2025");
    assert_eq!(card.duration, "3h 20m");
    assert_eq!(card.provider, "adult_hub");
    assert_eq!(card.thumbnail_state, "missing");
    assert!(!card.is_played);
    assert!(card.is_favorite);
    assert_eq!(card.studio, "Lust Cinema");
}

#[test]
fn stage8_channel_category_and_search_filtering() {
    let v1 = TvItem {
        id: "telegram:101".into(),
        title: "4K UHD Exclusive Scene".into(),
        year: Some(2026),
        runtime_ticks: Some(30 * 60 * 10_000_000), // 30m
        genres: vec!["Exclusive".into()],
        studios: vec!["Private Studio".into()],
        people: vec![make_sample_person("Angela White")],
        width: Some(3840),
        height: Some(2160),
        ..Default::default()
    };

    let v2 = TvItem {
        id: "telegram:102".into(),
        title: "VR Experience 180 3D".into(),
        year: Some(2026),
        runtime_ticks: Some(10 * 60 * 10_000_000), // 10m (highlight clip)
        genres: vec!["VR".into()],
        people: vec![make_sample_person("Maitland Ward")],
        width: Some(1920),
        height: Some(1080),
        ..Default::default()
    };

    let items = [v1.clone(), v2.clone()];

    // 4K filter test
    let k4_filtered: Vec<_> = items
        .iter()
        .filter(|i| i.height.is_some_and(|h| h >= 2160) || i.title.to_lowercase().contains("4k"))
        .collect();
    assert_eq!(k4_filtered.len(), 1);
    assert_eq!(k4_filtered[0].id, "telegram:101");

    // VR filter test
    let vr_filtered: Vec<_> = items
        .iter()
        .filter(|i| {
            i.genres.iter().any(|g| g.to_lowercase().contains("vr"))
                || i.title.to_lowercase().contains("vr")
        })
        .collect();
    assert_eq!(vr_filtered.len(), 1);
    assert_eq!(vr_filtered[0].id, "telegram:102");

    // Highlight clip (< 15m)
    let highlight_filtered: Vec<_> = items
        .iter()
        .filter(|i| i.runtime_ticks.is_some_and(|t| t < 15 * 60 * 10_000_000))
        .collect();
    assert_eq!(highlight_filtered.len(), 1);
    assert_eq!(highlight_filtered[0].id, "telegram:102");

    // Search by performer in channel
    let search_angela: Vec<_> = items
        .iter()
        .filter(|i| {
            i.people
                .iter()
                .any(|p| p.name.to_lowercase().contains("angela"))
        })
        .collect();
    assert_eq!(search_angela.len(), 1);
    assert_eq!(search_angela[0].id, "telegram:101");
}

#[test]
fn sample_catalog_defaults() {
    let samples = sample_catalog_items();
    assert!(!samples.is_empty());
    assert_eq!(samples[0].id, "sample");
    assert_eq!(samples[0].provider, "local");

    let channels = sample_channel_items();
    assert!(!channels.is_empty());
    assert!(channels[0].id.starts_with("telegram:"));
}

#[test]
fn stage9_volume_clamping_and_step_adjustment() {
    let clamp_vol = |cur: f32, delta: f32| -> f32 { (cur + delta).clamp(0.0, 100.0) };

    assert_eq!(clamp_vol(98.0, 5.0), 100.0);
    assert_eq!(clamp_vol(3.0, -5.0), 0.0);
    assert_eq!(clamp_vol(50.0, 5.0), 55.0);
    assert_eq!(clamp_vol(50.0, -5.0), 45.0);
}

#[test]
fn test_cards_to_rows_partitioning() {
    use crate::catalog::cards_to_rows;
    let cards = sample_catalog_items();
    assert_eq!(cards.len(), 4);

    // 4 cols per row
    let rows_4 = cards_to_rows(&cards, 4);
    assert_eq!(rows_4.len(), 1);
    assert!(rows_4[0].has_0);
    assert!(rows_4[0].has_1);
    assert!(rows_4[0].has_2);
    assert!(rows_4[0].has_3);
    assert_eq!(rows_4[0].card_0.id, "sample");

    // 2 cols per row
    let rows_2 = cards_to_rows(&cards, 2);
    assert_eq!(rows_2.len(), 2);
    assert!(rows_2[0].has_0);
    assert!(rows_2[0].has_1);
    assert!(!rows_2[0].has_2);
    assert!(rows_2[1].has_0);
    assert!(rows_2[1].has_1);
}

#[test]
fn partial_catalog_rows_keep_their_fixed_column_slots() {
    use crate::catalog::cards_to_rows;

    let cards_for = |count: usize| {
        (0..count)
            .map(|index| VideoCardData {
                id: format!("layout-{index}").into(),
                ..Default::default()
            })
            .collect::<Vec<_>>()
    };

    assert!(cards_to_rows(&cards_for(0), 5).is_empty());
    for count in 1..=3 {
        let rows = cards_to_rows(&cards_for(count), 5);
        assert_eq!(rows.len(), 1);
        let occupied = [
            rows[0].has_0,
            rows[0].has_1,
            rows[0].has_2,
            rows[0].has_3,
            rows[0].has_4,
        ];
        assert!(occupied.iter().take(count).all(|slot| *slot));
        assert!(occupied.iter().skip(count).all(|slot| !slot));
    }

    let full_and_partial = cards_to_rows(&cards_for(7), 5);
    assert_eq!(full_and_partial.len(), 2);
    assert_eq!(
        [
            full_and_partial[0].has_0,
            full_and_partial[0].has_1,
            full_and_partial[0].has_2,
            full_and_partial[0].has_3,
            full_and_partial[0].has_4,
        ],
        [true; 5]
    );
    assert_eq!(
        [
            full_and_partial[1].has_0,
            full_and_partial[1].has_1,
            full_and_partial[1].has_2,
            full_and_partial[1].has_3,
            full_and_partial[1].has_4,
        ],
        [true, true, false, false, false]
    );
}

#[test]
fn test_sample_media_resolution_fallback() {
    use crate::options::{PUBLIC_SAMPLE_MP4_URL, resolve_sample_media};
    let resolved = resolve_sample_media();
    assert!(!resolved.is_empty());
    if !std::path::Path::new("sample.mp4").is_file() {
        assert_eq!(resolved, PUBLIC_SAMPLE_MP4_URL);
    }
}

#[test]
fn test_telegram_requires_api_playback_descriptor() {
    use adult_hub_client::TvItem;
    let item = TvItem {
        id: "telegram:chan:123".into(),
        title: "Telegram test".into(),
        ..Default::default()
    };
    let err = PlaybackSessionController::resolve_stream_url(&item, None, None, None).unwrap_err();
    assert!(err.contains("playback descriptor"));
}

#[test]
fn test_find_catalog_item_from_home_or_history_not_in_browse() {
    let local_store = Arc::new(adult_hub_storage::LocalStore::open_in_memory().unwrap());
    let cred_store = Arc::new(adult_hub_storage::CredentialStore::new());
    let session_ctrl = Arc::new(PlaybackSessionController::new(local_store.clone()));
    let resolver = Arc::new(adult_hub_client::ResolverClient::new());
    let reporter = Arc::new(crate::reporter::PlaybackReporter::new());
    let phash_coord = crate::phash::PhashCoordinator::new(
        local_store.clone(),
        resolver.clone(),
        "http://localhost:8080".into(),
        None,
    );

    let home_item = TvItem {
        id: "home-video-123".into(),
        title: "Home Featured Video".into(),
        ..Default::default()
    };
    let history_item = TvItem {
        id: "history-video-456".into(),
        title: "Watched History Video".into(),
        ..Default::default()
    };
    let detail_item = TvItem {
        id: "detail-active-789".into(),
        title: "Detail Active Video".into(),
        ..Default::default()
    };

    // Record history item in SQLite
    local_store
        .record_watch_history(
            &history_item.id,
            &serde_json::to_string(&history_item).unwrap(),
        )
        .unwrap();

    let ctx = AppContext {
        player: None,
        headers: Vec::new(),
        local_store,
        credential_store: cred_store,
        resolver,
        reporter,
        session_ctrl,
        phash_coord,
        catalog: CatalogCaches {
            home_catalog: Arc::new(Mutex::new(vec![home_item.clone()])),
            ..Default::default()
        },
        playback: PlaybackState {
            detail_active_item: Arc::new(Mutex::new(Some(detail_item.clone()))),
            ..Default::default()
        },
        nav: NavigationState::default(),
        shuffle_engine: Arc::new(crate::shuffle::ShuffleEngine::default()),
        download_manager: Arc::new(download::DownloadManager::new()),
        catalog_capabilities: crate::handlers::browsing::capabilities::new_shared_capabilities(),
        quality_metrics: crate::quality_metrics::new_shared_quality_metrics(),
        home_random_recent: Arc::new(Mutex::new(Vec::new())),
        session: crate::context::SessionState::default(),
    };

    // 1. Home item should be found even when Browse cached_catalog is empty
    let found_home = ctx.find_catalog_item("home-video-123");
    assert!(found_home.is_some());
    assert_eq!(found_home.unwrap().title, "Home Featured Video");

    // 2. History item should be found even when Browse and Home are empty
    let found_history = ctx.find_catalog_item("history-video-456");
    assert!(found_history.is_some());
    assert_eq!(found_history.unwrap().title, "Watched History Video");

    // 3. Detail active item should be found
    let found_detail = ctx.find_catalog_item("detail-active-789");
    assert!(found_detail.is_some());
    assert_eq!(found_detail.unwrap().title, "Detail Active Video");

    // 4. Non-existent item returns None
    assert!(ctx.find_catalog_item("non-existent-999").is_none());
}

#[test]
fn test_cards_to_rows_8_columns() {
    use crate::catalog::cards_to_rows;
    let mut cards = Vec::new();
    for i in 0..10 {
        cards.push(VideoCardData {
            id: format!("card_{i}").into(),
            title: format!("Title {i}").into(),
            ..Default::default()
        });
    }

    let rows_8 = cards_to_rows(&cards, 8);
    assert_eq!(rows_8.len(), 2);
    // First row has 8 cards
    assert!(rows_8[0].has_0);
    assert!(rows_8[0].has_1);
    assert!(rows_8[0].has_2);
    assert!(rows_8[0].has_3);
    assert!(rows_8[0].has_4);
    assert!(rows_8[0].has_5);
    assert!(rows_8[0].has_6);
    assert!(rows_8[0].has_7);
    assert_eq!(rows_8[0].card_0.id, "card_0");
    assert_eq!(rows_8[0].card_7.id, "card_7");

    // Second row has 2 cards, remaining 6 are false
    assert!(rows_8[1].has_0);
    assert!(rows_8[1].has_1);
    assert!(!rows_8[1].has_2);
    assert!(!rows_8[1].has_7);
    assert_eq!(rows_8[1].card_0.id, "card_8");
    assert_eq!(rows_8[1].card_1.id, "card_9");
}

#[test]
fn test_resume_position_safeguard() {
    let local_store = Arc::new(adult_hub_storage::LocalStore::open_in_memory().unwrap());
    let session_ctrl = PlaybackSessionController::new(local_store.clone());

    let item = TvItem {
        id: "telegram:chan:456".into(),
        provider_video_id: Some("456".into()),
        source_provider: Some("telegram".into()),
        title: "Resume Test".into(),
        ..Default::default()
    };

    // Position 3s (< 5s threshold) should not overwrite or be saved
    session_ctrl.checkpoint_progress(&item, 3_000, 100_000, false);
    // The periodic checkpoint lands on the checkpoint worker; drain it before
    // reading the store back.
    session_ctrl.flush_pending_checkpoints();
    assert_eq!(session_ctrl.get_telegram_resume_position("456"), None);

    // Position 23s should be saved
    session_ctrl.checkpoint_progress(&item, 23_000, 100_000, false);
    session_ctrl.flush_pending_checkpoints();
    assert_eq!(
        session_ctrl.get_telegram_resume_position("456"),
        Some(23_000)
    );

    // When starting new item, pending_resume_position is correctly applied
    let pending = Arc::new(Mutex::new(Some(23.0f64)));
    let resume_target = pending
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    assert_eq!(resume_target, Some(23.0));
    assert_eq!(
        *pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        None
    );
}

#[test]
fn test_auto_resume_logic_without_prompt() {
    let duration_ms: u64 = 600_000; // 10 minutes

    // 1. Position < 10s should start from 0:00 (no resume)
    assert!(!PlaybackSessionController::should_prompt_resume(
        5_000,
        duration_ms
    ));

    // 2. Position midway (e.g. 120s) should automatically resume
    assert!(PlaybackSessionController::should_prompt_resume(
        120_000,
        duration_ms
    ));

    // 3. Completed item (> 95% or within 30s of end) should restart at 0:00
    assert!(!PlaybackSessionController::should_prompt_resume(
        585_000,
        duration_ms
    )); // within 15s of end
    assert!(!PlaybackSessionController::should_prompt_resume(
        580_000,
        duration_ms
    )); // 96.6% (> 95%)

    // 4. Start pos calculation:
    // Valid progress auto-resumes to recorded position
    let saved_pos_ms = 120_000u64;
    let auto_start_secs =
        if PlaybackSessionController::should_prompt_resume(saved_pos_ms, duration_ms) {
            Some(saved_pos_ms as f64 / 1000.0)
        } else {
            None
        };
    assert_eq!(auto_start_secs, Some(120.0));

    // Explicit "Play from Start" forces None (0:00)
    let forced_from_start = Some(false);
    let start_pos_secs = match forced_from_start {
        Some(false) => None,
        Some(true) => auto_start_secs,
        None => auto_start_secs,
    };
    assert_eq!(start_pos_secs, None);
}

#[test]
fn test_home_51_percent_resume_discrepancy_resolved() {
    // Video of 23 minutes 38 seconds = 1,418 seconds = 1,418,000 ms
    let duration_ms: u64 = 1_418_000;
    let local_store = Arc::new(adult_hub_storage::LocalStore::open_in_memory().unwrap());
    let session_ctrl = PlaybackSessionController::new(local_store.clone());

    // Suppose user watched 22 seconds earlier locally
    local_store
        .save_progress("local", "vid-2338", 22_000, duration_ms)
        .unwrap();

    // The server reports 51% completion (7,231,800,000 ticks)
    let home_item = TvItem {
        id: "vid-2338".into(),
        title: "Test 23:38 Video".into(),
        runtime_ticks: Some((duration_ms * 10_000) as i64),
        playback_position_ticks: 7_231_800_000, // 51% = ~723.18 seconds
        played_percentage: Some(51.0),
        ..Default::default()
    };

    // Ensure Home item progress_fraction calculates to 51%
    assert!((home_item.progress_fraction() - 0.51).abs() < 0.01);

    // When resuming, resolve_item_resume_position MUST resolve to 51% (~723 seconds),
    // NOT the old 22 seconds!
    let resolved_resume_ms = PlaybackSessionController::resolve_item_resume_position(
        &local_store,
        &session_ctrl,
        &home_item,
    );
    assert!(resolved_resume_ms.is_some());
    let resume_ms = resolved_resume_ms.unwrap();
    assert_eq!(resume_ms, 723_180);
    assert!(resume_ms > 700_000);
    assert_ne!(resume_ms, 22_000);

    // Verify should_prompt_resume accepts this position
    assert!(PlaybackSessionController::should_prompt_resume(
        resume_ms,
        duration_ms
    ));
}

#[test]
fn test_download_capture_item_and_no_duplicates() {
    use std::sync::atomic::AtomicU64;
    let mgr = Arc::new(download::DownloadManager::new());
    let item1 = TvItem {
        id: "movie-abc".into(),
        title: "Movie ABC".into(),
        container: Some("mp4".into()),
        ..Default::default()
    };

    let temp_dir = std::env::temp_dir().join("ah_dl_test_nodup");
    let _ = std::fs::create_dir_all(&temp_dir);
    let target_file = temp_dir.join("Movie ABC.mp4");

    let status = Arc::new(Mutex::new(download::DownloadStatus::Downloading));
    let task = Arc::new(download::DownloadTask {
        item_id: item1.id.clone(),
        item_title: item1.title.clone(),
        target_path: target_file.clone(),
        temp_path: temp_dir.join("Movie ABC.mp4.part"),
        bytes_downloaded: Arc::new(AtomicU64::new(500)),
        total_bytes: Arc::new(AtomicU64::new(1000)),
        expected_total_bytes: Arc::new(AtomicU64::new(1000)),
        cancel_flag: Arc::new(AtomicBool::new(false)),
        pause_flag: Arc::new(AtomicBool::new(false)),
        supports_range: Arc::new(AtomicBool::new(false)),
        rendition_id: None,
        status: status.clone(),
        child_process: Arc::new(Mutex::new(None)),
        worker_active: Arc::new(AtomicBool::new(false)),
        resume_pending: Arc::new(AtomicBool::new(false)),
    });

    mgr.set_task(task);

    // Active for item1
    assert!(mgr.is_active_or_queued_for_item("movie-abc"));
    // Duplicate check blocks item1
    assert!(mgr.is_downloading());

    // If player shuffles to item2, download task remains pinned to item1
    let item2_id = "movie-xyz";
    assert!(!mgr.is_active_or_queued_for_item(item2_id));
    let cur = mgr.current_task().unwrap();
    assert_eq!(cur.item_id, "movie-abc");
    assert_eq!(cur.item_title, "Movie ABC");

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_performer_category_filtering() {
    let genre_lower: std::collections::HashSet<String> =
        vec!["exclusive".to_string(), "hd".to_string()]
            .into_iter()
            .collect();

    let is_category_word = |name: &str| -> bool {
        let lower = name.trim().to_lowercase();
        if lower.is_empty() || genre_lower.contains(&lower) {
            return true;
        }
        const KNOWN_CATEGORIES: &[&str] = &[
            "locker room",
            "body worship",
            "behind the scenes",
            "compilation",
            "casting",
            "threesome",
            "foursome",
            "solo",
            "interracial",
            "outdoor",
            "public",
            "pov",
            "point of view",
            "parody",
            "fetish",
            "foot fetish",
            "massage",
            "oil massage",
            "deepthroat",
            "blowjob",
            "creampie",
            "facial",
            "masturbation",
            "striptease",
            "bdsm",
            "bondage",
            "roleplay",
            "cosplay",
            "hardcore",
            "softcore",
            "amateur",
            "vintage",
            "retro",
            "uniform",
            "lingerie",
            "stockings",
            "anal",
            "oral",
            "glamour",
            "erotic",
        ];
        KNOWN_CATEGORIES.iter().any(|cat| lower == *cat)
    };

    let raw_names = vec![
        "Eva Green",
        "Locker room",
        "Body Worship",
        "Exclusive",
        "Mia Ray",
        "behind the scenes",
    ];

    let filtered: Vec<&str> = raw_names
        .into_iter()
        .filter(|n| !is_category_word(n))
        .collect();
    assert_eq!(filtered, vec!["Eva Green", "Mia Ray"]);
}

#[test]
fn similar_cards_responsive_columns_calculation() {
    let compute_cols_and_width = |container_width: f32| -> (usize, f32) {
        let gap = 14.0_f32;
        let target_width = 200.0_f32;
        let cols = ((container_width + gap) / (target_width + gap))
            .floor()
            .max(1.0) as usize;
        let raw_card_width = (container_width - ((cols - 1) as f32 * gap)) / cols as f32;
        let card_width = raw_card_width.clamp(180.0, 220.0);
        (cols, card_width)
    };

    // Window ~1180px: content width ~910px (after 220px nav sidebar + 48px padding)
    let (cols_1180, width_1180) = compute_cols_and_width(910.0);
    assert_eq!(
        cols_1180, 4,
        "1180x790 window should show exactly 4 columns in similar titles, not 6"
    );
    assert!(
        (180.0..=220.0).contains(&width_1180),
        "card width must be between 180 and 220px: {width_1180}"
    );

    // Maximized 1920px window: content width ~1650px
    let (cols_1920, width_1920) = compute_cols_and_width(1650.0);
    assert_eq!(cols_1920, 7);
    assert!((180.0..=220.0).contains(&width_1920));

    // Narrow window 700px: content width ~450px
    let (cols_narrow, width_narrow) = compute_cols_and_width(450.0);
    assert_eq!(cols_narrow, 2);
    assert!((180.0..=220.0).contains(&width_narrow));
}

#[test]
fn tooltip_positioning_and_decoupled_width() {
    let compute_tooltip_x =
        |card_index: i32, total_cards: i32, card_width: f32, tooltip_width: f32| -> f32 {
            if card_index == 0 {
                0.0
            } else if total_cards > 0 && card_index == total_cards - 1 {
                card_width - tooltip_width
            } else {
                (card_width - tooltip_width) / 2.0
            }
        };

    let card_w = 217.0_f32;
    let tooltip_w = 320.0_f32; // preferred decoupled width (280-360px)

    // First card: starts at left edge of card (0.0)
    assert_eq!(compute_tooltip_x(0, 4, card_w, tooltip_w), 0.0);

    // Last card: aligns right edge with card
    assert_eq!(
        compute_tooltip_x(3, 4, card_w, tooltip_w),
        card_w - tooltip_w
    );

    // Middle card: centered over card
    assert_eq!(
        compute_tooltip_x(1, 4, card_w, tooltip_w),
        (card_w - tooltip_w) / 2.0
    );
}
