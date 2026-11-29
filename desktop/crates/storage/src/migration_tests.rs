use super::*;

#[test]
fn migrate_item_identity_moves_progress_and_history() {
    let store = LocalStore::open_in_memory().unwrap();
    let old_id = "telegram:5c23c503c114b8a273fd6ec9fbe0a031";
    let new_id = "telegram:-1001618765010:315:5377541844798282037";
    store
        .save_progress("local", old_id, 42_000, 120_000)
        .unwrap();
    store
        .record_watch_history(old_id, r#"{"id":"telegram:5c23","title":"Old row"}"#)
        .unwrap();

    store.migrate_item_identity(old_id, new_id).unwrap();

    assert!(store.get_progress("local", old_id).unwrap().is_none());
    assert_eq!(
        store.get_progress("local", new_id).unwrap(),
        Some((42_000, 120_000))
    );
    let history = store.get_watch_history(10).unwrap();
    assert_eq!(history.len(), 1);
    let parsed: serde_json::Value = serde_json::from_str(&history[0]).unwrap();
    assert_eq!(parsed["id"], new_id);
}

#[test]
fn forget_item_removes_all_telegram_spellings() {
    let store = LocalStore::open_in_memory().unwrap();
    let bare = "-1001618765010:315:5377541844798282037";
    for id in [bare.to_string(), format!("telegram:{bare}")] {
        let rec = TelegramProgressRecord {
            provider_video_id: id.clone(),
            channel_id: Some("telegram".into()),
            position_ms: 10_000,
            duration_ms: 60_000,
            title: "Stale".into(),
            thumbnail_url: None,
            is_played: false,
            updated_at: 1,
        };
        store.save_telegram_progress(&rec).unwrap();
        store
            .record_watch_history(&id, r#"{"id":"x","title":"Stale"}"#)
            .unwrap();
    }
    store.forget_item(bare).unwrap();
    assert!(store.get_telegram_progress(bare).unwrap().is_none());
    assert!(store.get_watch_history(10).unwrap().is_empty());
}
