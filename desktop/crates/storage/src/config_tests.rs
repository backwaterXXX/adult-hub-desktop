use super::*;

#[test]
fn config_export_and_import_roundtrip() {
    let store = LocalStore::open_in_memory().unwrap();

    // Default export
    let default_cfg = store.export_non_secret_config().unwrap();
    assert_eq!(default_cfg.version, 1);
    assert_eq!(default_cfg.cache_limit_mb, 256);
    assert_eq!(default_cfg.seek_step_sec, 15);
    assert_eq!(default_cfg.buffer_profile, "standard");
    assert!(!default_cfg.phash_on_playback);

    // Custom config matching Android Version 1 JSON schema
    let custom_json = r#"{
            "version": 1,
            "selectedLibraryId": "lib_adult_4k",
            "selectedLibraryName": "4K Ultra Adult",
            "resolverBaseUrl": "https://resolver.example.org",
            "cacheLimitMb": 512,
            "phashOnPlayback": true,
            "bufferProfile": "fast_start",
            "lowRamMode": true,
            "seekStepSec": 30,
            "autoplayNext": true,
            "selectedHomeCategoryIds": ["cat1", "cat2"],
            "hiddenChannelIds": ["chan_hidden_9"],
            "excludedTags": ["tag_a", "tag_b"],
            "autoUpdateEnabled": false
        }"#;

    store.import_non_secret_config_json(custom_json).unwrap();

    let exported = store.export_non_secret_config().unwrap();
    assert_eq!(exported.version, 1);
    assert_eq!(
        exported.selected_library_id.as_deref(),
        Some("lib_adult_4k")
    );
    assert_eq!(
        exported.selected_library_name.as_deref(),
        Some("4K Ultra Adult")
    );
    assert_eq!(
        exported.resolver_base_url.as_deref(),
        Some("https://resolver.example.org")
    );
    assert_eq!(exported.cache_limit_mb, 512);
    assert!(exported.phash_on_playback);
    assert_eq!(exported.buffer_profile, "fast_start");
    assert!(exported.low_ram_mode);
    assert_eq!(exported.seek_step_sec, 30);
    assert!(exported.autoplay_next);
    assert_eq!(
        exported.selected_home_category_ids,
        Some(vec!["cat1".into(), "cat2".into()])
    );
    assert_eq!(exported.hidden_channel_ids, vec!["chan_hidden_9"]);
    assert_eq!(exported.excluded_tags, vec!["tag_a", "tag_b"]);
    assert!(!exported.auto_update_enabled);

    // JSON string output is valid and can be re-imported
    let json_out = store.export_non_secret_config_json().unwrap();
    let store2 = LocalStore::open_in_memory().unwrap();
    store2.import_non_secret_config_json(&json_out).unwrap();
    let exported2 = store2.export_non_secret_config().unwrap();
    assert_eq!(exported, exported2);
}

#[test]
fn config_import_validation_rejects_unsupported_version_without_partial_apply() {
    let store = LocalStore::open_in_memory().unwrap();

    // Initial setup
    store.set_setting("cache_limit_mb", "100").unwrap();
    store.set_setting("seek_step_sec", "10").unwrap();

    // Attempt import with unsupported version 2
    let invalid_version_json = r#"{
            "version": 2,
            "cacheLimitMb": 9999,
            "seekStepSec": 60,
            "bufferProfile": "standard"
        }"#;

    let res = store.import_non_secret_config_json(invalid_version_json);
    assert!(res.is_err());
    assert!(
        res.unwrap_err()
            .to_string()
            .contains("Unsupported configuration version: 2")
    );

    // Settings must remain completely unmodified
    assert_eq!(
        store.get_setting("cache_limit_mb").unwrap().as_deref(),
        Some("100")
    );
    assert_eq!(
        store.get_setting("seek_step_sec").unwrap().as_deref(),
        Some("10")
    );
}

#[test]
fn config_import_validation_rejects_invalid_values() {
    let store = LocalStore::open_in_memory().unwrap();
    store.set_setting("buffer_profile", "standard").unwrap();

    // Invalid buffer profile
    let bad_profile = r#"{
            "version": 1,
            "bufferProfile": "hyper_stream",
            "cacheLimitMb": 256,
            "seekStepSec": 15
        }"#;
    assert!(store.import_non_secret_config_json(bad_profile).is_err());
    assert_eq!(
        store.get_setting("buffer_profile").unwrap().as_deref(),
        Some("standard")
    );

    // Negative cache limit
    let negative_cache = r#"{
            "version": 1,
            "cacheLimitMb": -10,
            "seekStepSec": 15,
            "bufferProfile": "standard"
        }"#;
    assert!(store.import_non_secret_config_json(negative_cache).is_err());

    // Zero or negative seek step
    let zero_seek = r#"{
            "version": 1,
            "cacheLimitMb": 256,
            "seekStepSec": 0,
            "bufferProfile": "standard"
        }"#;
    assert!(store.import_non_secret_config_json(zero_seek).is_err());
}
