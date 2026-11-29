use super::*;
use adult_hub_client::TvItem;
use adult_hub_storage::StoredPhashJob;

#[test]
fn validates_adult_hub_video_id() {
    let mut item = TvItem {
        id: "telegram:-100123456789:456:789".into(),
        title: "Test".into(),
        overview: None,
        year: None,
        runtime_ticks: None,
        genres: vec![],
        tags: vec![],
        studios: vec![],
        people: vec![],
        primary_image_tag: None,
        backdrop_image_tag: None,
        thumb_image_tag: None,
        child_count: None,
        is_favorite: false,
        playback_position_ticks: 0,
        played_percentage: None,
        is_played: false,
        provider_video_id: None,
        source_provider: None,
        media_source_id: None,
        container: None,
        file_size_bytes: None,
        is_placeholder_source: false,
        width: None,
        height: None,
        community_rating: None,
    };

    // Matching id
    assert_eq!(
        adult_hub_video_id(&item).as_deref(),
        Some("telegram:-100123456789:456:789")
    );

    // provider_video_id takes precedence and auto-prepends telegram:
    item.provider_video_id = Some("-100987:111:222".into());
    assert_eq!(
        adult_hub_video_id(&item).as_deref(),
        Some("telegram:-100987:111:222")
    );

    // Invalid format
    item.provider_video_id = Some("invalid_video_id".into());
    item.id = "some-library-uuid".into();
    assert_eq!(adult_hub_video_id(&item), None);
}

#[test]
fn resolves_phash_duration_precedence() {
    // 1 tick = 100ns -> 10 ticks = 1us.
    // 120_000_000 ticks = 12_000_000 us = 12s.
    assert_eq!(
        resolve_phash_duration_us(Some(120_000_000), Some(20_000)),
        Some(12_000_000)
    );

    // Fallback to player duration in ms * 1000
    assert_eq!(
        resolve_phash_duration_us(None, Some(35_000)),
        Some(35_000_000)
    );
    assert_eq!(
        resolve_phash_duration_us(Some(0), Some(35_000)),
        Some(35_000_000)
    );
    assert_eq!(resolve_phash_duration_us(None, None), None);
}

#[test]
fn status_formatting_records() {
    let queued = StoredPhashJob {
        resolver_scope: "test".into(),
        video_id: "v1".into(),
        job_id: Some("j1".into()),
        state: "queued".into(),
        error_code: None,
        duration_us: None,
        updated_at: 0,
    };
    assert_eq!(
        PhashCoordinator::status_for(&queued),
        PhashUiStatus {
            message: "Video matching queued on Resolver".into(),
            terminal: false,
        }
    );

    let done = StoredPhashJob {
        resolver_scope: "test".into(),
        video_id: "v1".into(),
        job_id: Some("j1".into()),
        state: "done".into(),
        error_code: None,
        duration_us: None,
        updated_at: 0,
    };
    assert_eq!(
        PhashCoordinator::status_for(&done),
        PhashUiStatus {
            message: "Video matching complete".into(),
            terminal: true,
        }
    );

    let failed = StoredPhashJob {
        resolver_scope: "test".into(),
        video_id: "v1".into(),
        job_id: Some("j1".into()),
        state: "failed".into(),
        error_code: Some("unsupported_codec".into()),
        duration_us: None,
        updated_at: 0,
    };
    assert_eq!(
        PhashCoordinator::status_for(&failed),
        PhashUiStatus {
            message: "Video matching failed (unsupported_codec)".into(),
            terminal: true,
        }
    );
}

#[test]
fn canonical_telegram_id_normalizes_every_known_spelling() {
    let canonical = "telegram:-100123456789:456:789";
    assert_eq!(canonical_telegram_id(canonical).as_deref(), Some(canonical));
    assert_eq!(
        canonical_telegram_id("-100123456789:456:789").as_deref(),
        Some(canonical)
    );
    assert_eq!(
        canonical_telegram_id("telegram:telegram:-100123456789:456:789").as_deref(),
        Some(canonical)
    );
    assert_eq!(
        canonical_telegram_id("  telegram:-100123456789:456:789  ").as_deref(),
        Some(canonical)
    );
    assert_eq!(
        canonical_telegram_id("213:7:1").as_deref(),
        Some("telegram:213:7:1")
    );
}

#[test]
fn canonical_telegram_id_rejects_values_that_are_not_telegram_refs() {
    for raw in [
        "",
        "   ",
        "telegram:",
        "some-library-uuid",
        "telegram:not-a-number:1:2",
        "-100123456789:456",
        "-100123456789:456:789:extra",
    ] {
        assert_eq!(canonical_telegram_id(raw), None, "raw={raw:?}");
    }
}

#[test]
fn is_terminal_state_only_accepts_finished_jobs() {
    for state in [
        "done",
        "DONE",
        "completed",
        "succeeded",
        "failed",
        "cancelled",
    ] {
        assert!(is_terminal_state(state), "state={state:?}");
    }
    for state in ["", "queued", "Submitting", "processing", "unknown"] {
        assert!(!is_terminal_state(state), "state={state:?}");
    }
}

#[test]
fn status_key_separates_scopes_for_the_same_video() {
    assert_eq!(status_key("scope", "video"), "scope\u{1f}video");
    assert_ne!(
        status_key("scope-a", "video"),
        status_key("scope-b", "video")
    );
    assert_ne!(
        status_key("scope", "video-1"),
        status_key("scope", "video-2")
    );
    assert_eq!(status_key("scope", "video"), status_key("scope", "video"));
}

#[test]
fn resolve_phash_duration_us_rejects_missing_zero_and_negative_inputs() {
    assert_eq!(resolve_phash_duration_us(None, None), None);
    assert_eq!(resolve_phash_duration_us(Some(0), None), None);
    assert_eq!(resolve_phash_duration_us(Some(-5), None), None);
    assert_eq!(resolve_phash_duration_us(Some(0), Some(0)), None);
    assert_eq!(resolve_phash_duration_us(Some(-1), Some(0)), None);
    // Fewer than ten ticks rounds down to zero microseconds, so the player
    // duration is the only remaining source.
    assert_eq!(resolve_phash_duration_us(Some(5), None), None);
    assert_eq!(resolve_phash_duration_us(Some(10), None), Some(1));
    assert_eq!(resolve_phash_duration_us(Some(5), Some(2)), Some(2_000));
}
